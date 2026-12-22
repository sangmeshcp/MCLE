#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_engine_mail::{
    address, mime, template, Limits, MailEngine, MailError, Outbound, Outcome, Template,
};
use mcle_sdk::{Host, Inspector, SandboxId, Scope};
use serde_json::json;

fn engine() -> (MailEngine, Host) {
    let host = mcle_core::build_host(&mcle_core::CoreOptions {
        clock: "fixed:2026-01-01T00:00:00Z".into(),
        ..Default::default()
    })
    .unwrap();
    (MailEngine::new(&host), host)
}

fn scope() -> Scope {
    Scope::Aws {
        account: "000000000000".into(),
        region: "us-east-1".into(),
    }
}

const LIMITS: Limits = Limits {
    bytes: 1024,
    recipients: 2,
};

fn mail(to: &[&str]) -> Outbound {
    Outbound {
        from: "Ann <ann@example.com>".into(),
        to: to.iter().map(|s| s.to_string()).collect(),
        subject: Some("Hi".into()),
        text: Some("body".into()),
        ..Outbound::default()
    }
}

fn send(e: &MailEngine, sb: &SandboxId, id: &str, m: Outbound) -> Result<(), MailError> {
    e.send(sb, &scope(), "ses", id.into(), m, LIMITS, &|a| {
        if a.starts_with("bounce") {
            Outcome::Bounced { permanent: true }
        } else {
            Outcome::Delivered
        }
    })
    .map(|_| ())
}

#[test]
fn captures_per_sandbox_and_survives_export_import_until_reset() {
    let (e, host) = engine();
    let (a, b) = (SandboxId("a".into()), SandboxId("b".into()));
    e.suppress(&a, &scope(), "Stop@example.com", &json!({}));
    send(&e, &a, "1", mail(&["bounce@x.io", "stop@example.com"])).unwrap();
    send(&e, &b, "2", mail(&["ok@x.io"])).unwrap();

    let rows = e.mailbox(&a, false);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["recipients"][0]["outcome"], "bounced");
    assert_eq!(rows[0]["recipients"][1]["outcome"], "suppressed");

    let parts = host.state.export();
    host.state.reset(None);
    assert!(e.list(&a).is_empty());
    host.state.import(parts);
    assert_eq!(e.list(&a).len(), 1);

    host.state.reset(Some(&a));
    assert!(e.list(&a).is_empty());
    assert_eq!(e.list(&b).len(), 1);
    assert_eq!(e.mailbox(&b, true).len(), 1);
    assert!(e.list(&b).is_empty());
}

#[test]
fn limits_and_header_injection_are_refused() {
    let (e, _) = engine();
    let sb = SandboxId::default();
    let bad = |m: Outbound| send(&e, &sb, "x", m).unwrap_err();
    assert_eq!(bad(mail(&[])), MailError::NoRecipients);
    assert!(matches!(
        bad(mail(&["a@x.io", "b@x.io", "c@x.io"])),
        MailError::TooManyRecipients { limit: 2 }
    ));
    for to in [
        "a@x.io\r\nBcc: evil@x.io",
        "no-at-sign",
        "a b@x.io",
        "<a@x.io",
    ] {
        assert!(send(&e, &sb, "x", mail(&[to])).is_err(), "{to:?}");
    }
    let mut m = mail(&["a@x.io"]);
    m.subject = Some("s\nX-Evil: 1".into());
    assert!(matches!(bad(m), MailError::Invalid(_)));
    let mut m = mail(&["a@x.io"]);
    m.headers = vec![("X-A: b".into(), "v".into())];
    assert!(matches!(bad(m), MailError::Invalid(_)));
    let mut m = mail(&["a@x.io"]);
    m.text = Some("x".repeat(2000));
    assert!(matches!(bad(m), MailError::TooLarge { limit: 1024 }));
    assert!(e.list(&sb).is_empty());
}

#[test]
fn a_loop_is_stopped_and_old_mail_is_evicted() {
    let (e, _) = engine();
    let sb = SandboxId::default();
    let sent = (0..150)
        .filter(|i| send(&e, &sb, &i.to_string(), mail(&["a@x.io"])).is_ok())
        .count();
    assert!((100..150).contains(&sent), "{sent}");
}

#[test]
fn verified_identities_cover_mailboxes_and_domains() {
    let (e, _) = engine();
    let sb = SandboxId::default();
    for name in ["Ann@Example.com", "corp.io"] {
        e.put_identity(
            &sb,
            &scope(),
            &mcle_engine_mail::Identity {
                name: name.into(),
                verified: true,
                ..Default::default()
            },
        );
    }
    for ok in ["ann@example.com", "A <b@corp.io>", "c@eu.corp.io"] {
        assert!(e.sender(&sb, &scope(), ok).is_some(), "{ok}");
    }
    for no in ["bob@example.com", "a@notcorp.io", "corp.io"] {
        assert!(e.sender(&sb, &scope(), no).is_none(), "{no}");
    }
}

#[test]
fn mime_is_decoded() {
    let raw = concat!(
        "From: =?utf-8?B?QW5u?= <ann@example.com>\r\n",
        "To: \"Doe, John\" <j@x.io>,\r\n two@x.io\r\n",
        "Subject: =?utf-8?Q?caf=C3=A9?= =?utf-8?Q?_ok?=\r\n",
        "Content-Type: multipart/mixed; boundary=\"m\"\r\n\r\n",
        "preamble\r\n--m\r\n",
        "Content-Type: multipart/alternative; boundary=a\r\n\r\n",
        "--a\r\nContent-Type: text/plain; charset=utf-8\r\n",
        "Content-Transfer-Encoding: quoted-printable\r\n\r\nl=C3=B6ng =\r\nline\r\n",
        "--a\r\nContent-Type: text/html\r\n\r\n<b>hi</b>\r\n--a--\r\n",
        "--m\r\nContent-Type: application/pdf\r\nContent-Transfer-Encoding: base64\r\n",
        "Content-Disposition: attachment; filename*=utf-8''r%C3%A9.pdf\r\n\r\nJVBE\r\nRg==\r\n",
        "--m--\r\nepilogue"
    );
    let p = mime::parse(raw.as_bytes(), 1 << 20).unwrap();
    assert_eq!(p.from.as_deref(), Some("Ann <ann@example.com>"));
    assert_eq!(p.to, ["\"Doe, John\" <j@x.io>", "two@x.io"]);
    assert_eq!(p.subject.as_deref(), Some("café ok"));
    assert_eq!(p.text.as_deref(), Some("löng line"));
    assert_eq!(p.html.as_deref(), Some("<b>hi</b>"));
    assert_eq!(p.attachments.len(), 1);
    assert_eq!(p.attachments[0].filename.as_deref(), Some("ré.pdf"));
    assert_eq!(p.attachments[0].content, b"%PDF");
}

#[test]
fn hostile_mime_is_refused_without_panicking() {
    let parse = |s: &str| mime::parse(s.as_bytes(), 1 << 20);
    let mut nested = String::new();
    for i in 0..20 {
        nested.push_str(&format!(
            "Content-Type: multipart/mixed; boundary=b{i}\r\n\r\n--b{i}\r\n"
        ));
    }
    let many = format!(
        "Content-Type: multipart/mixed; boundary=b\r\n\r\n{}--b--",
        "--b\r\n\r\nx\r\n".repeat(200)
    );
    for bad in [
        "",
        "\r\n\r\nno headers",
        " folded first\r\n\r\n",
        "no colon\r\n\r\n",
        "Subject: a\rBcc: b@x.io\r\n\r\n",
        "Subject: =?utf-8?B?YQ0KQmNjOiBiQHguaW8=?=\r\n\r\n",
        "Content-Type: multipart/mixed\r\n\r\nx",
        "Content-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nnever closed",
        "Content-Transfer-Encoding: base64\r\nSubject: a\r\n\r\n!!!!",
        "Content-Transfer-Encoding: uuencode\r\nSubject: a\r\n\r\nx",
        nested.as_str(),
        many.as_str(),
        &format!("Subject: {}\r\n\r\n", "a".repeat(70_000)),
    ] {
        assert!(parse(bad).is_err(), "{:?}", &bad[..bad.len().min(60)]);
    }
    assert!(matches!(
        mime::parse(b"Subject: a\r\n\r\nxxxx", 8),
        Err(MailError::TooLarge { limit: 8 })
    ));
    // Truncated encoded words and escapes are kept as text.
    for odd in [
        "Subject: =?utf-8?Q?=\r\n\r\n=",
        "Subject: =?\r\n\r\n=Z",
        "A: =?x?B?!!?=\r\n\r\n",
    ] {
        parse(odd).unwrap();
    }
    assert_eq!(
        address::split_list("\"a\\\",b\" <c@x.io>; d@x.io"),
        ["\"a\\\",b\" <c@x.io>", "d@x.io"]
    );
}

#[test]
fn templates_render_names_and_refuse_helpers() {
    let data = json!({"user": {"name": "<A>"}, "n": 3});
    let t = Template {
        name: "t".into(),
        subject: "Hi {{ user.name }}".into(),
        text: "{{n}}".into(),
        html: "<p>{{user.name}}{{{user.name}}}</p>".into(),
        ..Default::default()
    };
    let r = t.render(&data).unwrap();
    assert_eq!(r.subject, "Hi <A>");
    assert_eq!(r.html.as_deref(), Some("<p>&lt;A&gt;<A></p>"));
    assert_eq!(
        t.render(&json!({})),
        Err(MailError::TemplateVariableMissing("user.name".into()))
    );
    for bad in ["{{#if a}}x{{/if}}", "{{> p}}", "{{a"] {
        assert!(template::check(bad).is_err(), "{bad}");
    }
}
