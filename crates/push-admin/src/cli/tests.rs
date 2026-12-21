use super::*;

fn args(line: &str) -> Vec<String> {
    line.split_whitespace().map(str::to_string).collect()
}

const ID: &str = "00000000-0000-0000-0000-000000000002";
const CONVERSATION: &str = "00000000-0000-0000-0000-00000000000a";

fn export(line: &str) -> ExportArgs {
    match parse(&args(line)).unwrap() {
        Command::Export(export) => export,
        other => panic!("{other:?}"),
    }
}

fn usage(line: &str) -> String {
    parse(&args(line)).unwrap_err().0
}

#[test]
fn an_export_names_its_days_and_target() {
    let found =
        export("audit export --from 2026-12-01 --to 2026-12-19 --out /var/push-audit-exports/c1");

    assert_eq!(found.from, "2026-12-01");
    assert_eq!(found.to, "2026-12-19");
    assert_eq!(found.out, "/var/push-audit-exports/c1");
    assert!(found.conversation.is_none() && found.actor.is_none());
    assert!(found.server.is_none() && !found.json);
}

#[test]
fn an_export_may_name_a_conversation_a_server_and_json_output() {
    let found = export(&format!(
        "audit export --from 2026-12-01 --to 2026-12-19 --out blob://acct/exports/c \
         --conversation {CONVERSATION} --server https://audit.example:8090 --json"
    ));

    assert_eq!(found.conversation.unwrap().to_string(), CONVERSATION);
    assert_eq!(found.server.as_deref(), Some("https://audit.example:8090"));
    assert!(found.json);
}

#[test]
fn a_user_or_an_agent_is_an_actor_who_is_both_author_and_member_unless_told() {
    let base = "audit export --from 2026-12-01 --to 2026-12-02 --out /x";

    let user = export(&format!("{base} --user {ID}"));
    let agent = export(&format!("{base} --agent {ID} --as author"));
    let member = export(&format!("{base} --user {ID} --as member"));

    assert_eq!(user.actor.unwrap().mode, "both");
    assert_eq!(agent.actor.as_ref().unwrap().mode, "author");
    assert_eq!(agent.actor.unwrap().id.to_string(), ID);
    assert_eq!(member.actor.unwrap().mode, "member");
}

#[test]
fn as_without_an_actor_and_both_kinds_of_actor_are_usage_errors() {
    let base = "audit export --from 2026-12-01 --to 2026-12-02 --out /x";

    assert!(usage(&format!("{base} --as author")).contains("--as"));
    assert!(usage(&format!("{base} --user {ID} --agent {ID}")).contains("--user"));
    assert!(usage(&format!("{base} --user {ID} --as owner")).contains("author, member or both"));
}

#[test]
fn a_missing_flag_a_bad_day_a_bad_id_and_an_unknown_flag_are_usage_errors() {
    let base = "audit export --from 2026-12-01 --to 2026-12-02 --out /x";

    assert!(usage("audit export --from 2026-12-01 --out /x").contains("--to"));
    assert!(usage("audit export --from 2026-12-01 --to 2026-12-02").contains("--out"));
    assert!(usage("audit export --from 2026-02-30 --to 2026-12-02 --out /x").contains("--from"));
    assert!(usage("audit export --from 2026-12-01 --to tomorrow --out /x").contains("--to"));
    assert!(usage(&format!("{base} --user nobody")).contains("--user"));
    assert!(usage(&format!("{base} --conversation 7")).contains("--conversation"));
    assert!(usage(&format!("{base} --sink s3")).contains("--sink"));
    assert!(usage(&format!("{base} --from 2026-12-02")).contains("twice"));
    assert!(usage("audit export --from").contains("needs a value"));
}

#[test]
fn status_takes_json_and_a_server() {
    assert_eq!(
        parse(&args("audit status")).unwrap(),
        Command::Status(StatusArgs {
            server: None,
            json: false
        })
    );
    assert_eq!(
        parse(&args("audit status --json --server http://audit:8090")).unwrap(),
        Command::Status(StatusArgs {
            server: Some("http://audit:8090".into()),
            json: true
        })
    );
}

#[test]
fn help_unknown_commands_and_no_command_are_told_apart() {
    for line in [
        "--help",
        "-h",
        "help",
        "audit --help",
        "audit export --help",
    ] {
        assert_eq!(parse(&args(line)).unwrap(), Command::Help, "{line}");
    }
    assert!(usage("").contains("usage"));
    assert!(usage("users list").contains("users"));
    assert!(usage("audit purge").contains("purge"));
}

#[test]
fn a_load_names_its_days_and_may_name_who_it_is_for() {
    let line =
        format!("audit load --from 2026-12-01 --to 2026-12-03 --user {ID} --as author --json");

    let Command::Load(found) = parse(&args(&line)).unwrap() else {
        panic!("not a load");
    };

    assert_eq!(
        (found.from.as_str(), found.to.as_str()),
        ("2026-12-01", "2026-12-03")
    );
    assert_eq!(found.actor.unwrap().mode, "author");
    assert!(found.json && found.conversation.is_none() && found.server.is_none());
}

#[test]
fn a_load_needs_both_days_and_has_no_target() {
    assert!(usage("audit load --from 2026-12-01").contains("--to is required"));
    assert!(usage("audit load --from 2026-12-01 --to 2026-12-02 --out /x").contains("--out"));
}

#[test]
fn an_erase_needs_a_subject_and_a_reason_and_reads_its_month() {
    let id = "00000000-0000-0000-0000-000000000007";

    let Command::Erase(found) = parse(&args(&format!(
        "audit erase --subject {id} --reason erasure_request --through 2026-06 --json"
    )))
    .unwrap() else {
        panic!("an erase");
    };

    assert_eq!(found.subject.to_string(), id);
    assert_eq!(found.through.as_deref(), Some("2026-06"));
    assert!(found.json);
    assert!(usage("audit erase --reason r").contains("--subject is required"));
    assert!(usage(&format!("audit erase --subject {id}")).contains("--reason is required"));
    let late = format!("audit erase --subject {id} --reason r --through June");
    assert!(usage(&late).contains("--through"));
}
