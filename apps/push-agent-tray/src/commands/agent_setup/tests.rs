use super::*;

fn json(extra: &str) -> String {
    format!(
        r#"{{"code":"ONE-TIME","server":"https://chat.example.com","name":"  coda ","workFolder":" C:\\work ","coda":"coda","mode":{{"mode":"plan","ownAgents":false}}{extra}}}"#
    )
}

#[test]
fn the_page_sends_camel_case_and_the_name_is_trimmed() {
    let form: SetupFormJson = serde_json::from_str(&json("")).unwrap();
    let form = form.into_form();
    assert_eq!(form.name, "coda");
    assert_eq!(form.server, "https://chat.example.com");
    assert_eq!(form.coda, "coda");
    assert_eq!(
        form.mode.mode,
        push_tray_core::agent_mode::DefaultMode::Plan
    );
    assert_eq!(form.work_folder, PathBuf::from("C:\\work"));
    assert!(form.code == "ONE-TIME", "the code goes on unchanged");
}

#[test]
fn an_unknown_field_is_refused() {
    assert!(serde_json::from_str::<SetupFormJson>(&json(r#","extra":1"#)).is_err());
    let snake = json("").replace("workFolder", "work_folder");
    assert!(serde_json::from_str::<SetupFormJson>(&snake).is_err());
}

#[test]
fn only_windows_has_a_key_store() {
    assert_eq!(has_plain_key(), !cfg!(windows));
}

#[test]
fn the_sentence_for_a_folder_that_was_not_added_names_the_folder() {
    let sentence = not_added_sentence(Path::new("C:\\agents\\coda"));
    assert_eq!(
        sentence,
        "The agent is connected, but the tray could not add it. Use Add agent folder… and pick C:\\agents\\coda."
    );
}

#[test]
fn the_answers_to_the_page_have_the_names_it_reads() {
    let info = serde_json::to_value(SetupInfo { plain_key: true }).unwrap();
    assert_eq!(info, serde_json::json!({"plain_key": true}));
    let added = Added {
        id: "a".into(),
        thumbprint: "AB:CD".into(),
    };
    assert_eq!(
        serde_json::to_value(added).unwrap(),
        serde_json::json!({"id": "a", "thumbprint": "AB:CD"})
    );
}

#[test]
fn a_folder_that_is_in_the_tray_already_is_a_success() {
    let folder = Path::new("C:\\agents\\coda");
    let added = after_refused_add(true, folder, "AB:CD".into()).unwrap();
    assert_eq!(added.id, instance_id(folder));
    assert_eq!(added.thumbprint, "AB:CD");
}

#[test]
fn a_folder_that_is_not_in_the_tray_gives_the_sentence() {
    let folder = Path::new("C:\\agents\\coda");
    let error = after_refused_add(false, folder, "AB:CD".into())
        .err()
        .unwrap();
    assert_eq!(error, not_added_sentence(folder));
}
