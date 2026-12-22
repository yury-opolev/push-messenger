use super::*;

fn answer(parts: &[(&str, &str, &str)]) -> String {
    let mut text = String::from(
        "--batchresponse_1\r\nContent-Type: multipart/mixed; boundary=changesetresponse_1\r\n\r\n",
    );
    for (status, headers, body) in parts {
        text.push_str(&format!(
            "--changesetresponse_1\r\nContent-Type: application/http\r\n\r\nHTTP/1.1 {status}\r\n{headers}\r\n{body}\r\n"
        ));
    }
    text.push_str("--changesetresponse_1--\r\n--batchresponse_1--\r\n");
    text
}

fn error(code: &str) -> String {
    format!("{{\"odata.error\":{{\"code\":\"{code}\",\"message\":{{\"value\":\"m\"}}}}}}")
}

#[test]
fn keys_are_encoded_and_a_quote_is_doubled() {
    assert_eq!(encode_key("20261220.0000_a-b~c"), "20261220.0000_a-b~c");
    assert_eq!(encode_key("a'b c/d"), "a''b%20c%2Fd");
    assert_eq!(entity_path("t", "p", "r"), "t(PartitionKey='p',RowKey='r')");
}

#[test]
fn a_changeset_holds_each_step_with_its_verb_version_and_body() {
    let entity = || Entity::new("p", "r").with("A", "x");
    let steps = [
        Operation::Insert(entity()),
        Operation::InsertOrReplace(entity()),
        Operation::merge(entity(), "W/\"1\""),
        Operation::delete("r", "*"),
    ];

    let (content_type, body) = changeset("http://h/acct", "t", "p", &steps, "b");

    let text = String::from_utf8(body).unwrap();
    assert_eq!(content_type, "multipart/mixed; boundary=batch_b");
    assert!(
        text.starts_with(
            "--batch_b\r\nContent-Type: multipart/mixed; boundary=changeset_b\r\n\r\n"
        )
    );
    assert!(text.ends_with("--changeset_b--\r\n--batch_b--\r\n"));
    for line in [
        "POST http://h/acct/t HTTP/1.1\r\n",
        "PUT http://h/acct/t(PartitionKey='p',RowKey='r') HTTP/1.1\r\n",
        "MERGE http://h/acct/t(PartitionKey='p',RowKey='r') HTTP/1.1\r\n",
        "DELETE http://h/acct/t(PartitionKey='p',RowKey='r') HTTP/1.1\r\n",
        "If-Match: W/\"1\"\r\n",
        "If-Match: *\r\n",
        "{\"A\":\"x\",\"PartitionKey\":\"p\",\"RowKey\":\"r\"}\r\n",
    ] {
        assert!(text.contains(line), "{line}\n{text}");
    }
    assert_eq!(text.matches("--changeset_b\r\n").count(), 4);
}

#[test]
fn a_finished_changeset_gives_the_versions_in_order() {
    let text = answer(&[
        ("204 No Content", "ETag: W/\"datetime'1'\"\r\n", ""),
        ("204 No Content", "", ""),
    ]);

    let done = outcome(&text).unwrap();

    assert_eq!(
        done,
        Outcome::Done(vec![Some("W/\"datetime'1'\"".into()), None])
    );
}

#[test]
fn a_refused_step_is_a_conflict_a_stale_version_or_a_missing_entity() {
    let refused = |status: &str, code: &str| outcome(&answer(&[(status, "", &error(code))]));

    assert_eq!(
        refused("409 Conflict", "EntityAlreadyExists").unwrap(),
        Outcome::Conflict
    );
    assert_eq!(
        refused("412 Precondition Failed", "UpdateConditionNotSatisfied").unwrap(),
        Outcome::PreconditionFailed
    );
    assert_eq!(
        refused("404 Not Found", "TableNotFound").unwrap(),
        Outcome::Missing
    );
}

#[test]
fn another_failure_and_an_empty_or_odd_answer_are_errors() {
    let busy = outcome(&answer(&[(
        "503 Service Unavailable",
        "",
        &error("ServerBusy"),
    )]));
    let deleting = outcome(&answer(&[(
        "409 Conflict",
        "",
        &error("TableBeingDeleted"),
    )]));

    assert!(
        matches!(busy, Err(TableError::Status { status: 503, ref code }) if code == "ServerBusy")
    );
    assert!(matches!(
        deleting,
        Err(TableError::Status { status: 409, .. })
    ));
    assert!(matches!(outcome(""), Err(TableError::Malformed(_))));
    assert!(matches!(
        outcome("HTTP/1.1 teapot\r\n"),
        Err(TableError::Status { status: 0, .. })
    ));
    assert_eq!(error_code("not json"), None);
}
