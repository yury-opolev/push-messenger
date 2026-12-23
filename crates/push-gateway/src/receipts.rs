//! The receipt frame a `ReceiptChanged` notification becomes.

use push_proto::internal::v1::{ReceiptChanged, receipt_changed};
use push_proto::v1::frame::Body;
use push_proto::v1::{self, GroupReceipts, Receipt, receipt};

/// The frame for `changed`; none when it names no positions.
pub(crate) fn frame(changed: ReceiptChanged) -> Option<Body> {
    let positions = match changed.positions? {
        receipt_changed::Positions::Direct(direct) => {
            receipt::Positions::Direct(v1::DirectReceipt {
                user_id: direct.user_id,
                delivered_seq: direct.delivered_seq,
                read_seq: direct.read_seq,
            })
        }
        receipt_changed::Positions::Group(group) => receipt::Positions::Group(GroupReceipts {
            all_delivered_seq: group.all_delivered_seq,
            all_read_seq: group.all_read_seq,
        }),
    };
    Some(Body::Receipt(Receipt {
        conversation_id: changed.conversation_id,
        positions: Some(positions),
    }))
}

#[cfg(test)]
mod tests {
    use push_proto::internal::v1::{DirectReceipt, GroupReceipt};

    use super::*;

    #[test]
    fn a_group_receipt_keeps_both_positions() {
        let changed = ReceiptChanged {
            conversation_id: vec![1; 16],
            positions: Some(receipt_changed::Positions::Group(GroupReceipt {
                all_delivered_seq: 5,
                all_read_seq: 3,
            })),
        };
        let Some(Body::Receipt(receipt)) = frame(changed) else {
            panic!("not a receipt");
        };
        assert_eq!(receipt.conversation_id, vec![1; 16]);
        assert_eq!(
            receipt.positions,
            Some(receipt::Positions::Group(GroupReceipts {
                all_delivered_seq: 5,
                all_read_seq: 3,
            }))
        );
    }

    #[test]
    fn a_receipt_without_positions_is_no_frame() {
        let changed = ReceiptChanged {
            conversation_id: vec![1; 16],
            positions: None,
        };
        assert!(frame(changed).is_none());
        let direct = receipt_changed::Positions::Direct(DirectReceipt::default());
        let changed = ReceiptChanged {
            conversation_id: Vec::new(),
            positions: Some(direct),
        };
        assert!(frame(changed).is_some());
    }
}
