//! What every replica knows about the pushes of a call: a hash in Redis beside the call record.
//!
//! It is not part of the record. An older version that writes the record again would drop a field
//! that it does not know, and with it the way to end the ringing.
//!
//! ```text
//! id       the random id of the notifications
//! <device> "sending" while a ring push is on its way, "sent" once it may have arrived
//! end      why the call no longer rings
//! skip     the device that answered
//! ender    who wrote the end, so that a repeated write gets the same answer
//! ```
//!
//! Exactly one side tells a device about the end. If the ring push was sent before the end, it
//! is the replica that ends the call. If the ring push was still on its way, it is the task that
//! sent it, once that is done. So an end never goes out before its own ring.

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use push_domain::{DeviceId, UserId};
use redis::RedisResult;
use redis::aio::ConnectionManager;
use ring::digest;
use uuid::Uuid;

use super::super::redis::{RedisCalls, Script, bounded, call_key};
use super::notice::{Ending, NoticeId};

/// How long the hash outlives the ring deadline.
const EXTRA_TTL_MS: i64 = 60_000;
/// How long an end is kept, for a ring push that is still on its way.
const ENDED_TTL: Duration = Duration::from_secs(120);
/// Calls that are pushed for one caller and one callee in [`CAP_WINDOW`].
const MAX_PUSHED_CALLS: u32 = 6;
const CAP_WINDOW: Duration = Duration::from_secs(600);

fn push_key(call: Uuid) -> String {
    format!("calls:{{calls}}:push:{call}")
}

/// The two are hashed, so the name of the counter does not say who calls whom.
fn cap_key(caller: UserId, callee: UserId) -> String {
    let pair = [caller.0.into_bytes(), callee.0.into_bytes()].concat();
    let hash = digest::digest(&digest::SHA256, &pair);
    let name = URL_SAFE_NO_PAD.encode(&hash.as_ref()[..16]);
    format!("calls:{{calls}}:push-cap:{name}")
}

/// Marks a ring push as on its way: 1, or 0 when the call no longer rings. KEYS: the hash, the
/// call. ARGV: the device, the id, the TTL in ms. A call that an older version ended has no
/// `end`, but its record is gone.
const START: &str = r"
if redis.call('HEXISTS', KEYS[1], 'end') == 1 or redis.call('EXISTS', KEYS[2]) == 0 then
  return 0
end
redis.call('HSET', KEYS[1], 'id', ARGV[2], ARGV[1], 'sending')
redis.call('PEXPIRE', KEYS[1], ARGV[3])
return 1
";

/// Notes what became of a ring push. KEYS as in START. ARGV: the device, 1 when the push may have
/// arrived. Answers the end that the device must now be told, or ''.
const FINISH: &str = r"
if ARGV[2] ~= '1' then redis.call('HDEL', KEYS[1], ARGV[1]); return '' end
local reason = redis.call('HGET', KEYS[1], 'end')
if reason then
  redis.call('HDEL', KEYS[1], ARGV[1])
  if redis.call('HGET', KEYS[1], 'skip') == ARGV[1] then return '' end
  return reason
end
if redis.call('EXISTS', KEYS[2]) == 0 then return 'ended' end
redis.call('HSET', KEYS[1], ARGV[1], 'sent')
return ''
";

/// Writes the end, once for each call. KEYS: the hash. ARGV: the reason, the device to leave out,
/// a random value for this write, the TTL in ms. Answers the id and the devices whose ring push
/// was sent.
const END: &str = r"
local ender = redis.call('HGET', KEYS[1], 'ender')
if ender and ender ~= ARGV[3] then return {} end
redis.call('HSET', KEYS[1], 'end', ARGV[1], 'skip', ARGV[2], 'ender', ARGV[3])
redis.call('PEXPIRE', KEYS[1], ARGV[4])
local fields = redis.call('HGETALL', KEYS[1])
local found = {redis.call('HGET', KEYS[1], 'id') or ''}
for i = 1, #fields, 2 do
  if fields[i + 1] == 'sent' and fields[i] ~= ARGV[2] then table.insert(found, fields[i]) end
end
return found
";

/// Counts a call in a window that starts with the first one. KEYS: the counter. ARGV: the window
/// in seconds.
const COUNT: &str = r"
local count = redis.call('INCR', KEYS[1])
if count == 1 then redis.call('EXPIRE', KEYS[1], ARGV[1]) end
return count
";

/// The devices that must be told that a call no longer rings, and the id of their notification.
pub(super) struct Pushed {
    pub(super) id: NoticeId,
    pub(super) devices: Vec<DeviceId>,
}

pub(super) struct Ledger {
    connection: ConnectionManager,
    start: Script,
    finish: Script,
    end: Script,
    count: Script,
}

impl Ledger {
    /// Beside the calls of `redis`, on the same connection.
    pub(super) fn new(redis: &RedisCalls) -> Self {
        Self {
            connection: redis.connection.clone(),
            start: Script::new(START),
            finish: Script::new(FINISH),
            end: Script::new(END),
            count: Script::new(COUNT),
        }
    }

    /// Whether a ring push for `device` may go out now. The call rings for `left_ms` more.
    pub(super) async fn start(
        &self,
        call: Uuid,
        device: DeviceId,
        id: &NoticeId,
        left_ms: i64,
    ) -> RedisResult<bool> {
        let keys = [push_key(call), call_key(call)];
        let ttl_ms = left_ms.max(0) + EXTRA_TTL_MS;
        let args = [device.0.to_string(), id.text(), ttl_ms.to_string()];
        let (may_go, _): (i64, bool) =
            bounded(self.start.run(&self.connection, &keys, &args)).await?;
        Ok(may_go == 1)
    }

    /// A ring push is done. `may_have_arrived` is false only when it surely did not. Answers the
    /// end that the caller must now tell the device.
    pub(super) async fn finish(
        &self,
        call: Uuid,
        device: DeviceId,
        may_have_arrived: bool,
    ) -> RedisResult<Option<Ending>> {
        let keys = [push_key(call), call_key(call)];
        let args = [device.0.to_string(), u8::from(may_have_arrived).to_string()];
        let (reason, _): (String, bool) =
            bounded(self.finish.run(&self.connection, &keys, &args)).await?;
        Ok((!reason.is_empty()).then(|| Ending::from_name(&reason)))
    }

    /// The call no longer rings. Answers whom the caller must tell now; `answering` is left out.
    pub(super) async fn end(
        &self,
        call: Uuid,
        ending: Ending,
        answering: Option<DeviceId>,
    ) -> RedisResult<Option<Pushed>> {
        let args = [
            ending.as_str().to_owned(),
            answering
                .map(|device| device.0.to_string())
                .unwrap_or_default(),
            Uuid::new_v4().to_string(),
            ENDED_TTL.as_millis().to_string(),
        ];
        let keys = [push_key(call)];
        let (found, _): (Vec<String>, bool) =
            bounded(self.end.run(&self.connection, &keys, &args)).await?;
        let mut found = found.into_iter();
        let Some(id) = found.next().and_then(|id| NoticeId::parse(&id)) else {
            return Ok(None);
        };
        let devices = found
            .filter_map(|device| Uuid::parse_str(&device).ok().map(DeviceId))
            .collect();
        Ok(Some(Pushed { id, devices }))
    }

    /// Counts one more pushed call of `caller` to `callee`; whether it is within the limit.
    pub(super) async fn is_within_cap(&self, caller: UserId, callee: UserId) -> RedisResult<bool> {
        let keys = [cap_key(caller, callee)];
        let args = [CAP_WINDOW.as_secs().to_string()];
        let (count, _): (u32, bool) =
            bounded(self.count.run(&self.connection, &keys, &args)).await?;
        Ok(count <= MAX_PUSHED_CALLS)
    }
}
