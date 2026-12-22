//! The statements of the hot store. Each takes its values as parameters.

/// Inserts a batch from parallel arrays. The members come as `{id,id}` texts, because
/// the lists of the rows differ in length. A row that exists already is left as it is.
pub const INSERT: &str = "\
    INSERT INTO audit.record \
        (day, shard, seq, record_id, conversation_id, actor_id, kind, occurred_at, members, line) \
    SELECT day, shard, seq, record_id, conversation_id, actor_id, kind, occurred_at, \
           members::uuid[], line \
    FROM UNNEST($1::date[], $2::int[], $3::bigint[], $4::uuid[], $5::uuid[], $6::uuid[], \
                $7::text[], $8::timestamptz[], $9::text[], $10::text[]) \
        AS batch(day, shard, seq, record_id, conversation_id, actor_id, kind, occurred_at, \
                 members, line) \
    ON CONFLICT DO NOTHING";

pub const MARK_LOADED: &str = "\
    INSERT INTO audit.loaded_day (day, shard, manifest, records, rehydrated_until) \
    VALUES ($1, $2, $3, $4, $5) \
    ON CONFLICT DO NOTHING";

/// The lines that may match a query: $1 and $2 bound the days, $3 is the conversation, $4 the
/// actor, $5 whether the actor's own records count and $6 whether those of the conversations
/// that listed the actor count.
pub const CANDIDATES: &str = "\
    SELECT line FROM audit.record AS record \
    WHERE record.day BETWEEN $1 AND $2 \
      AND ($3::uuid IS NULL OR record.conversation_id = $3) \
      AND ($4::uuid IS NULL OR ($5 AND record.actor_id = $4) OR ($6 AND \
           record.conversation_id IN (SELECT listed.conversation_id FROM audit.record AS listed \
               WHERE listed.day BETWEEN $1 AND $2 AND listed.members @> ARRAY[$4::uuid]))) \
    ORDER BY record.day, record.shard, record.seq";

/// The lines of one day of one shard, in chain order.
pub const DAY_LINES: &str =
    "SELECT line FROM audit.record WHERE day = $1 AND shard = $2 ORDER BY seq";

/// The days of a range that were loaded whole, with their manifests.
pub const LOADED_DAYS: &str = "\
    SELECT day, shard, manifest, records, rehydrated_until FROM audit.loaded_day \
    WHERE day BETWEEN $1 AND $2 ORDER BY day, shard";

pub const ENSURE_DAYS: &str = "\
    SELECT audit.create_day(day::date) FROM generate_series($1::date, $2::date, '1 day') AS day";

pub const DAYS: &str = "SELECT day, bytes, manifest, rehydrated_until FROM audit.day_status()";

pub const DROP_DAY: &str = "SELECT audit.drop_day($1)";

pub const EXTEND_LOAN: &str = "SELECT audit.extend_loan($1, $2)";

pub const DROP_EXPIRED_LOAN: &str = "SELECT audit.drop_expired_loan($1)";

pub const RESET_DAY: &str = "SELECT audit.reset_day($1)";

/// Takes a session lock on a day. The first key is the hot store's own, the second the day.
pub const TRY_LOCK_DAY: &str = "SELECT pg_try_advisory_lock(1096041044, $1)";

/// The bytes of the lines and their number for each kind.
pub const FAMILY_SIZES: &str = "SELECT kind, bytes, records FROM audit.family_sizes()";

pub const EXPIRE_SUBJECT: &str = "SELECT audit.expire_subject($1, $2)";
