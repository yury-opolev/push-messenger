use super::protocol::*;

#[test]
#[cfg(target_os = "macos")]
fn macos_launchservices_register_and_unregister_synthetic_scheme() {
    let scheme = format!(
        "com.push-messenger.test.{}.{}",
        std::process::id(),
        crate::runtime::now()
    );
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("target")
        .join(&scheme);
    let registry = Registrations::new(root.clone(), std::env::current_exe().unwrap());
    assert!(matches!(
        registry.ensure(&scheme, None).unwrap(),
        Registration::Ready
    ));
    assert!(matches!(
        registry.ensure(&scheme, None).unwrap(),
        Registration::Ready
    ));
    registry.remove(&scheme).unwrap();
    assert!(!root.join(format!("scheme-{scheme}.json")).exists());
    assert!(matches!(
        registry.ensure(&scheme, None).unwrap(),
        Registration::Ready
    ));
    registry.retain(&[]).unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
#[cfg(target_os = "linux")]
fn linux_registration_in_isolated_user_directories() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("target")
        .join(format!("oauth-xdg-{}", std::process::id()));
    if std::env::var_os("PUSH_TEST_XDG_ROOT").is_none() {
        std::fs::create_dir_all(&root).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "protocol_tests::linux_registration_in_isolated_user_directories",
                "--nocapture",
            ])
            .env("PUSH_TEST_XDG_ROOT", &root)
            .env("HOME", &root)
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_CURRENT_DESKTOP", "")
            .output()
            .unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let root = std::path::PathBuf::from(std::env::var_os("PUSH_TEST_XDG_ROOT").unwrap());
    let scheme = format!("com.push-messenger.test.{}", std::process::id());
    let registry = Registrations::new(root.join("journals"), std::env::current_exe().unwrap());
    assert!(matches!(
        registry.ensure(&scheme, None).unwrap(),
        Registration::Ready
    ));
    registry.remove(&scheme).unwrap();
    assert!(
        !root
            .join("data")
            .join("applications")
            .join(format!("push-agent-tray-{scheme}.desktop"))
            .exists()
    );
    let applications = root.join("data").join("applications");
    std::fs::write(applications.join("foreign.desktop"),
        format!("[Desktop Entry]\nType=Application\nName=Foreign\nExec=true %u\nMimeType=x-scheme-handler/{scheme};\n")).unwrap();
    assert!(
        std::process::Command::new("xdg-mime")
            .args([
                "default",
                "foreign.desktop",
                &format!("x-scheme-handler/{scheme}")
            ])
            .status()
            .unwrap()
            .success()
    );
    let token = match registry.ensure(&scheme, None).unwrap() {
        Registration::Conflict { confirmation, .. } => confirmation,
        _ => panic!("must confirm foreign default"),
    };
    let replaced = registry.ensure(&scheme, Some(&token));
    assert!(
        matches!(replaced, Ok(Registration::Ready)),
        "{replaced:?}; defaults={:?}",
        std::fs::read_to_string(root.join("config").join("mimeapps.list"))
    );
    registry.remove(&scheme).unwrap();
    let output = std::process::Command::new("xdg-mime")
        .args(["query", "default", &format!("x-scheme-handler/{scheme}")])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        "foreign.desktop"
    );
}

#[test]
#[cfg(windows)]
fn hkcu_protocol_conflict_confirmation_and_exact_restoration() {
    use winreg::{RegKey, enums::*};
    let scheme = format!(
        "com.push-messenger.test.{}.{}",
        std::process::id(),
        crate::runtime::now()
    );
    let path = format!(r"Software\Classes\{scheme}");
    let user = RegKey::predef(HKEY_CURRENT_USER);
    assert!(user.open_subkey(&path).is_err());
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("target")
        .join(&scheme);
    let registration = Registrations::new(root.clone(), std::env::current_exe().unwrap());
    assert!(matches!(
        registration.ensure(&scheme, None).unwrap(),
        Registration::Ready
    ));
    let key = user.open_subkey(&path).unwrap();
    assert_eq!(key.get_value::<String, _>("URL Protocol").unwrap(), "");
    let command = key
        .open_subkey(r"shell\open\command")
        .unwrap()
        .get_value::<String, _>("")
        .unwrap();
    assert!(command.ends_with("\" --oauth-callback \"%1\""));
    registration.remove(&scheme).unwrap();
    assert!(user.open_subkey(&path).is_err());

    let foreign = user.create_subkey(&path).unwrap().0;
    foreign.set_value("URL Protocol", &"").unwrap();
    foreign
        .set_raw_value(
            "arbitrary",
            &winreg::RegValue {
                vtype: REG_BINARY,
                bytes: (&[7u8, 8, 9][..]).into(),
            },
        )
        .unwrap();
    foreign
        .create_subkey(r"shell\open\command")
        .unwrap()
        .0
        .set_value("", &"\"foreign.exe\" \"%1\"")
        .unwrap();
    drop(foreign);
    let token = match registration.ensure(&scheme, None).unwrap() {
        Registration::Conflict {
            handler,
            confirmation,
        } => {
            assert!(handler.contains("foreign.exe"));
            confirmation
        }
        _ => panic!("must not overwrite a foreign handler"),
    };
    assert!(matches!(
        registration.ensure(&scheme, Some("stale")).unwrap(),
        Registration::Conflict { .. }
    ));
    assert!(matches!(
        registration.ensure(&scheme, Some(&token)).unwrap(),
        Registration::Ready
    ));
    let updated = Registrations::new(root.clone(), root.join("updated tray.exe"));
    assert!(matches!(
        updated.ensure(&scheme, None).unwrap(),
        Registration::Ready
    ));
    updated.retain(&[]).unwrap();
    let foreign = user.open_subkey(&path).unwrap();
    assert_eq!(
        foreign.get_raw_value("arbitrary").unwrap().bytes.as_ref(),
        [7, 8, 9]
    );
    assert_eq!(
        foreign
            .open_subkey(r"shell\open\command")
            .unwrap()
            .get_value::<String, _>("")
            .unwrap(),
        "\"foreign.exe\" \"%1\""
    );
    drop(foreign);
    user.delete_subkey_all(&path).unwrap();
    std::fs::remove_dir_all(root).unwrap();
}
