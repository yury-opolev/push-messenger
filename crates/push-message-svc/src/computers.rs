//! What a person's devices hear about the person's computers, and auth-svc's reports of changes.

use push_audit::record::system::{ConnectedBy, EndedBy};
use push_domain::{ComputerChange, ComputerChangeStep, ComputerId, Event, UserId};
use push_proto::id_bytes;
use push_proto::internal::v1::computer_change::Step;
use push_proto::internal::v1::notification::Kind;
use push_proto::internal::v1::{self as internal};
use push_proto::v1::{ComputerConnectedBy, ComputersEvent, ConnectedComputer};
use tonic::Status;
use uuid::Uuid;

use crate::convert::{from_micros, invalid, parse_id};
use crate::notify::message;

/// The notification of an event about computers; none for any other event.
pub(crate) fn notification(event: &Event) -> Option<(String, Vec<u8>)> {
    let (owner, connected) = match event {
        Event::ComputersChanged { owner } => (owner, None),
        Event::ComputerConnected {
            owner,
            computer,
            name,
            by,
        } => {
            let connected = ConnectedComputer {
                computer_id: id_bytes(computer.0),
                name: name.clone(),
                connected_by: wire(*by).into(),
            };
            (owner, Some(connected))
        }
        _ => return None,
    };
    let kind = Kind::ComputersChanged(ComputersEvent { connected });
    Some(message(owner.0, kind))
}

fn wire(by: ConnectedBy) -> ComputerConnectedBy {
    match by {
        ConnectedBy::Browser => ComputerConnectedBy::Browser,
        ConnectedBy::Code => ComputerConnectedBy::Code,
    }
}

/// The change that the worker reports. One that names no step or no way is a mistake.
pub(crate) fn change(reported: internal::ComputerChange) -> Result<ComputerChange, Status> {
    let step = match reported.step() {
        Step::Connected => ComputerChangeStep::Connected {
            by: match reported.connected_by() {
                ComputerConnectedBy::Browser => ConnectedBy::Browser,
                ComputerConnectedBy::Code => ConnectedBy::Code,
                ComputerConnectedBy::Unspecified => return Err(invalid("connected_by")),
            },
            is_new: reported.is_new,
        },
        Step::Renamed => ComputerChangeStep::Renamed,
        Step::EndedByOwner => ComputerChangeStep::Ended(EndedBy::Owner),
        Step::EndedByComputer => ComputerChangeStep::Ended(EndedBy::Computer),
        Step::EndedByTime => ComputerChangeStep::Ended(EndedBy::Time),
        Step::EndedByOperator => ComputerChangeStep::Ended(EndedBy::Operator),
        Step::Unspecified => return Err(invalid("step")),
    };
    Ok(ComputerChange {
        event: parse_id(&reported.event_id, "event_id", |id: Uuid| id)?,
        owner: parse_id(&reported.owner_user_id, "owner_user_id", UserId)?,
        computer: parse_id(&reported.computer_id, "computer_id", ComputerId)?,
        step,
        at: from_micros(reported.changed_at)?,
        key_thumbprint: reported.key_thumbprint,
        name: reported.name,
    })
}

#[cfg(test)]
mod tests {
    use prost::Message;

    use super::*;

    fn reported(step: Step, by: ComputerConnectedBy) -> internal::ComputerChange {
        internal::ComputerChange {
            event_id: id_bytes(Uuid::from_u128(1)),
            owner_user_id: id_bytes(Uuid::from_u128(2)),
            computer_id: id_bytes(Uuid::from_u128(3)),
            step: step.into(),
            key_thumbprint: "key".to_owned(),
            name: "Desk".to_owned(),
            connected_by: by.into(),
            is_new: true,
            changed_at: 1_797_724_800_000_000,
        }
    }

    #[test]
    fn every_step_is_read_and_a_missing_one_is_refused() {
        use ComputerConnectedBy::{Browser, Code, Unspecified};
        let connected = |by| ComputerChangeStep::Connected { by, is_new: true };
        for (step, by, expected) in [
            (Step::Connected, Browser, connected(ConnectedBy::Browser)),
            (Step::Connected, Code, connected(ConnectedBy::Code)),
            (Step::Renamed, Unspecified, ComputerChangeStep::Renamed),
            (
                Step::EndedByOwner,
                Unspecified,
                ComputerChangeStep::Ended(EndedBy::Owner),
            ),
            (
                Step::EndedByComputer,
                Unspecified,
                ComputerChangeStep::Ended(EndedBy::Computer),
            ),
            (
                Step::EndedByTime,
                Unspecified,
                ComputerChangeStep::Ended(EndedBy::Time),
            ),
            (
                Step::EndedByOperator,
                Unspecified,
                ComputerChangeStep::Ended(EndedBy::Operator),
            ),
        ] {
            let read = change(reported(step, by)).unwrap();
            assert_eq!(read.step, expected);
            assert_eq!(read.owner, UserId(Uuid::from_u128(2)));
            assert_eq!(read.at.to_rfc3339(), "2026-12-20T00:00:00+00:00");
        }
        assert!(change(reported(Step::Unspecified, Browser)).is_err());
        assert!(change(reported(Step::Connected, Unspecified)).is_err());
        let mut nobody = reported(Step::Renamed, Unspecified);
        nobody.owner_user_id.clear();
        assert!(change(nobody).is_err());
    }

    #[test]
    fn only_a_new_computer_is_named() {
        let owner = UserId(Uuid::from_u128(2));
        let kind = |event: &Event| {
            let (_, payload) = notification(event).unwrap();
            let notification = internal::Notification::decode(payload.as_slice()).unwrap();
            notification.kind.unwrap()
        };
        let changed = kind(&Event::ComputersChanged { owner });
        assert_eq!(changed, Kind::ComputersChanged(ComputersEvent::default()));
        let connected = kind(&Event::ComputerConnected {
            owner,
            computer: ComputerId(Uuid::from_u128(3)),
            name: "Desk".to_owned(),
            by: ConnectedBy::Code,
        });
        let expected = ConnectedComputer {
            computer_id: id_bytes(Uuid::from_u128(3)),
            name: "Desk".to_owned(),
            connected_by: ComputerConnectedBy::Code.into(),
        };
        assert_eq!(
            connected,
            Kind::ComputersChanged(ComputersEvent {
                connected: Some(expected)
            })
        );
    }
}
