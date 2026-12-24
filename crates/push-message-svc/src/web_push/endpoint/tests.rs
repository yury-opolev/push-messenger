use super::*;

fn all() -> Services {
    Services::new([
        PushService::Google,
        PushService::Apple,
        PushService::Microsoft,
        PushService::Mozilla,
    ])
}

fn assert_refused(reason: Refused, addresses: &[&str]) {
    for address in addresses {
        assert_eq!(Endpoint::parse(address, &all()), Err(reason), "{address:?}");
    }
}

#[test]
fn takes_the_addresses_of_the_known_services() {
    for (address, service) in [
        (
            "https://fcm.googleapis.com/fcm/send/abc:APA91-_x",
            PushService::Google,
        ),
        ("https://web.push.apple.com/QOt2x", PushService::Apple),
        (
            "https://wns2-par02p.notify.windows.com/w/?token=BQYAAAC%2bx%3d",
            PushService::Microsoft,
        ),
        (
            "https://updates.push.services.mozilla.com/wpush/v2/gAAAA",
            PushService::Mozilla,
        ),
    ] {
        let endpoint = Endpoint::parse(address, &all()).unwrap();
        assert_eq!(endpoint.service(), service);
        assert_eq!(endpoint.as_str(), address);
    }
}

#[test]
fn takes_only_services_that_are_switched_on() {
    let google = Services::new([PushService::Google]);

    assert!(Endpoint::parse("https://fcm.googleapis.com/x", &google).is_ok());
    assert_eq!(
        Endpoint::parse("https://web.push.apple.com/x", &google),
        Err(Refused::Host)
    );
    assert_eq!(
        Endpoint::parse("https://fcm.googleapis.com/x", &Services::new([])),
        Err(Refused::Host)
    );
}

#[test]
fn keeps_the_normal_form_of_an_address() {
    let endpoint = Endpoint::parse("HTTPS://FCM.GoogleAPIs.com:443/a/../b", &all()).unwrap();

    assert_eq!(endpoint.as_str(), "https://fcm.googleapis.com/b");
}

#[test]
fn refuses_other_schemes() {
    assert_refused(
        Refused::NotHttps,
        &[
            "http://fcm.googleapis.com/x",
            "http://fcm.googleapis.com:443/x",
            "ftp://fcm.googleapis.com/x",
            "file:///etc/passwd",
            "wss://fcm.googleapis.com/x",
        ],
    );
}

#[test]
fn refuses_other_ports() {
    assert_refused(
        Refused::Port,
        &[
            "https://fcm.googleapis.com:80/x",
            "https://fcm.googleapis.com:8443/x",
            "https://fcm.googleapis.com:0/x",
        ],
    );
}

#[test]
fn refuses_user_info() {
    assert_refused(
        Refused::UserInfo,
        &[
            "https://user@fcm.googleapis.com/x",
            "https://user:word@fcm.googleapis.com/x",
            "https://:word@fcm.googleapis.com/x",
            "https://fcm.googleapis.com@evil.example/x",
        ],
    );
}

#[test]
fn refuses_a_fragment() {
    assert_refused(Refused::Fragment, &["https://fcm.googleapis.com/x#y"]);
}

#[test]
fn refuses_ip_addresses() {
    assert_refused(
        Refused::Host,
        &[
            "https://127.0.0.1/x",
            "https://127.1/x",
            "https://2130706433/x",
            "https://0x7f000001/x",
            "https://169.254.169.254/latest/meta-data",
            "https://[::1]/x",
            "https://[::ffff:10.0.0.1]/x",
        ],
    );
}

#[test]
fn refuses_hosts_that_only_look_like_a_push_service() {
    assert_refused(
        Refused::Host,
        &[
            "https://localhost/x",
            "https://evil.example/fcm.googleapis.com",
            "https://fcm.googleapis.com.evil.example/x",
            "https://fcm.googleapis.com./x",
            "https://evil-fcm.googleapis.com/x",
            "https://a.fcm.googleapis.com/x",
            "https://googleapis.com/x",
            "https://xn--fcm-googleapis.com/x",
            "https://push.apple.com/x",
            "https://.push.apple.com/x",
            "https://a..push.apple.com/x",
            "https://evilpush.apple.com/x",
            "https://web.push.apple.com./x",
            "https://web.push.apple.com.evil.example/x",
            "https://xn--wb-bja.push.apple.com/x",
            "https://a_b.push.apple.com/x",
            "https://evilnotify.windows.com/x",
            "https://notify.windows.com/x",
        ],
    );
}

#[test]
fn refuses_what_is_not_a_plain_url() {
    assert_refused(
        Refused::NotAUrl,
        &[
            "",
            "fcm.googleapis.com/x",
            "https://",
            " https://fcm.googleapis.com/x",
            "https://fcm.googleapis.com/x\r\nHost: evil.example",
            "https://fcm.goo\tgleapis.com/x",
            "https://fcm.googleapis.com\\@evil.example/x",
            "https://fcm.g\u{43e}\u{43e}gleapis.com/x",
            "https://\u{ff46}cm.googleapis.com/x",
        ],
    );
}

#[test]
fn refuses_a_long_address() {
    let base = "https://fcm.googleapis.com/";
    let longest = format!("{base}{}", "a".repeat(MAX_ENDPOINT_BYTES - base.len()));
    // Each quotation mark takes three bytes in the normal form.
    let grows = format!("{base}{}", "\"".repeat(1000));

    assert!(Endpoint::parse(&longest, &all()).is_ok());
    assert_refused(Refused::TooLong, &[&format!("{longest}a"), &grows]);
}

#[test]
fn the_audience_is_the_origin() {
    let endpoint = Endpoint::parse("https://web.push.apple.com/secret?a=b", &all()).unwrap();

    assert_eq!(endpoint.audience(), "https://web.push.apple.com");
}

#[test]
fn debug_shows_only_the_service() {
    let endpoint = Endpoint::parse("https://web.push.apple.com/secret", &all()).unwrap();

    assert_eq!(format!("{endpoint:?}"), "Endpoint(apple)");
}
