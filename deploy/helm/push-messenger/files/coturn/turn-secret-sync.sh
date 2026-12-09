#!/bin/sh
# Keeps coturn's TURN REST shared secrets (calls.turn.internal.secretSource database) in its
# SQLite user database equal to the mounted secret files, so a rotation needs no restart:
# coturn reads the secrets from the database on every authentication.
#
#   turn-secret-sync.sh --once   one pass; exits 1 when it cannot sync (the seed init container)
#   turn-secret-sync.sh          a pass every TURN_SYNC_INTERVAL seconds (the sidecar)
#
# Environment: TURN_SECRET_FILE, optional TURN_SECRET_SECONDARY_FILE, TURN_REALM, TURN_DB,
# TURN_SYNC_INTERVAL, TURN_SYNC_MARKER (the readiness probe's file: created by a successful
# --once pass, and by the loop after a successful pass when missing; never removed),
# TURN_LOG_DIR (where turnadmin writes a log file per run: /var/tmp).
# Secret values are never printed: turnadmin's output is discarded when it is given a
# secret, and messages name the keys only.
set -u
umask 077

realm="${TURN_REALM:?TURN_REALM must be set}"
db="${TURN_DB:-/var/lib/coturn/turndb}"
interval="${TURN_SYNC_INTERVAL:-30}"
marker="${TURN_SYNC_MARKER:-/var/tmp/turn-secrets-synced}"
logdir="${TURN_LOG_DIR:-/var/tmp}"
suffix="[$realm]"
nl='
'
cr="$(printf '\r')"

log() {
    printf '%s\n' "$*" >&2
}

# Succeeds when the newline-separated list $1 holds the line $2 (no word splitting).
contains() {
    while IFS= read -r entry; do
        if [ "$entry" = "$2" ]; then
            return 0
        fi
    done <<EOF
$1
EOF
    return 1
}

# The realm's secrets in the database, one per line. turnadmin -S prints "<secret>[<realm>]"
# and its own log lines on stdout; only the former end with "[<realm>]". turnadmin exits 0
# even when it cannot open the database, so callers verify the result by listing again.
list_secrets() {
    listing="$(turnadmin -S -r "$realm" -b "$db" </dev/null 2>/dev/null)"
    status=$?
    if [ "$status" -ne 0 ]; then
        return "$status"
    fi
    secrets=""
    while IFS= read -r line; do
        case "$line" in
            *"$suffix")
                secret="${line%"$suffix"}"
                if [ -n "$secret" ]; then
                    secrets="$secrets$secret$nl"
                fi
                ;;
        esac
    done <<EOF
$listing
EOF
    return 0
}

# Reads a secret file into $value as auth-svc does: only terminal CR and LF characters are
# removed. The TURN secret rule is auth-svc's too: at least 16 visible ASCII characters
# (0x21 to 0x7E), so the database never holds a secret auth-svc would refuse.
read_secret() {
    value="$(cat -- "$1" 2>/dev/null)" || {
        log "turn secret sync: $2 is unreadable; keeping the database"
        return 1
    }
    # $(...) drops trailing LFs only; a CR before them ("a\r\n\r\n") goes here.
    while :; do
        case "$value" in
            *"$cr" | *"$nl") value="${value%?}" ;;
            *) break ;;
        esac
    done
    case "$value" in
        *[!!-~]*)
            log "turn secret sync: $2 must be at least 16 visible ASCII characters; keeping the database"
            return 1
            ;;
    esac
    if [ "${#value}" -lt 16 ]; then
        log "turn secret sync: $2 must be at least 16 visible ASCII characters; keeping the database"
        return 1
    fi
}

# The turnadmin log files in $logdir, one per line.
turnadmin_logs() {
    for file in "$logdir"/turn_*.log; do
        if [ -e "$file" ]; then
            printf '%s\n' "$file"
        fi
    done
}

# Removes the log files turnadmin wrote during a pass (one per run, never rotated), so the
# sidecar does not fill the emptyDir. coturn itself logs to stdout.
remove_new_logs() {
    while IFS= read -r file; do
        if [ -n "$file" ] && ! contains "$1" "$file"; then
            rm -f "$file"
        fi
    done <<EOF
$(turnadmin_logs)
EOF
}

synced=false

sync_pass() {
    read_secret "${TURN_SECRET_FILE:?TURN_SECRET_FILE must be set}" turn-shared-secret || return 1
    primary="$value"
    desired="$primary$nl"
    if [ -n "${TURN_SECRET_SECONDARY_FILE:-}" ]; then
        read_secret "$TURN_SECRET_SECONDARY_FILE" turn-shared-secret-secondary || return 1
        if [ "$value" = "$primary" ]; then
            log "turn secret sync: turn-shared-secret-secondary must differ from turn-shared-secret; keeping the database"
            return 1
        fi
        desired="$desired$value$nl"
    fi
    configured=$(printf '%s' "$desired" | grep -c '')

    if ! list_secrets; then
        log "turn secret sync failed (turnadmin exit $status); keeping the database"
        return 1
    fi
    current="$secrets"

    # Add first, then remove: coturn accepts both old and new credentials in between.
    added=0
    while IFS= read -r secret; do
        if [ -n "$secret" ] && ! contains "$current" "$secret"; then
            turnadmin -s "$secret" -r "$realm" -b "$db" </dev/null >/dev/null 2>&1
            status=$?
            if [ "$status" -ne 0 ]; then
                log "turn secret sync failed (turnadmin exit $status); keeping the database"
                return 1
            fi
            added=$((added + 1))
        fi
    done <<EOF
$desired
EOF
    removed=0
    while IFS= read -r secret; do
        if [ -n "$secret" ] && ! contains "$desired" "$secret"; then
            turnadmin -X "$secret" -r "$realm" -b "$db" </dev/null >/dev/null 2>&1
            status=$?
            if [ "$status" -ne 0 ]; then
                log "turn secret sync failed (turnadmin exit $status); keeping the database"
                return 1
            fi
            removed=$((removed + 1))
        fi
    done <<EOF
$current
EOF

    if [ "$added" -gt 0 ] || [ "$removed" -gt 0 ] || [ "$synced" = false ]; then
        if ! list_secrets; then
            log "turn secret sync failed (turnadmin exit $status); keeping the database"
            return 1
        fi
        # The database must now hold exactly the configured secrets.
        count=0
        while IFS= read -r secret; do
            if [ -n "$secret" ]; then
                count=$((count + 1))
                if ! contains "$desired" "$secret"; then
                    count=-1
                    break
                fi
            fi
        done <<EOF
$secrets
EOF
        if [ "$count" -ne "$configured" ]; then
            log "turn secret sync failed (the database at $db does not hold the configured secrets); keeping the database"
            return 1
        fi
        log "turn secrets synced: $configured configured, $added added, $removed removed"
    fi
    synced=true
    return 0
}

# One pass, without leaving turnadmin's log files behind.
run_pass() {
    logs="$(turnadmin_logs)"
    sync_pass
    result=$?
    remove_new_logs "$logs"
    return "$result"
}

# The seed creates the readiness marker after its pass; the sidecar only creates it again
# after a successful pass (an emptyDir outlives the sidecar's restarts, so a crash never
# makes the pod NotReady and drops relayed calls).
if [ "${1:-}" = "--once" ]; then
    run_pass || exit 1
    touch "$marker" || exit 1
    exit 0
fi

trap 'exit 0' TERM INT
while :; do
    if run_pass && [ ! -e "$marker" ]; then
        touch "$marker"
    fi
    sleep "$interval" &
    wait $!
done
