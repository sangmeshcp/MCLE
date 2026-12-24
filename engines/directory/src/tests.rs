#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;

/// A new password that every policy here accepts.
fn password() -> String {
    let random: [u8; 8] = ring::rand::generate(&SystemRandom::new()).unwrap().expose();
    format!("aA1!{:x}", u64::from_be_bytes(random))
}

fn user(name: &str) -> User {
    User {
        id: format!("id-{name}"),
        username: name.into(),
        attributes: BTreeMap::new(),
        password: Some(PasswordHash::new(&password()).unwrap()),
        srp: None,
        status: UserStatus::Confirmed,
        password_expires: None,
        enabled: true,
        groups: BTreeSet::new(),
        totp: None,
        totp_pending: None,
        mfa_enabled: false,
        created: 0,
        updated: 0,
    }
}

fn setup() -> (Host, Directory, SandboxId) {
    let opts = mcle_core::CoreOptions {
        clock: "fixed:2026-01-01T00:00:00Z".into(),
        ..Default::default()
    };
    let host = mcle_core::build_host(&opts).unwrap();
    let dir = Directory::new(&host);
    (host, dir, SandboxId::default())
}

fn advance(host: &Host, secs: u64) {
    host.clock.advance(time::Duration::seconds(secs as i64));
}

#[test]
fn passwords_are_salted_and_state_is_reported_only_to_their_owner() {
    let (_, d, sb) = setup();
    let own = password();
    let mut u = user("a");
    u.password = Some(PasswordHash::new(&own).unwrap());
    u.status = UserStatus::Unconfirmed;
    d.create_user(&sb, "p", &u).unwrap();
    assert_eq!(d.create_user(&sb, "p", &u), Err(DirectoryError::UserExists));
    assert_ne!(
        PasswordHash::new(&own).unwrap().hash,
        PasswordHash::new(&own).unwrap().hash
    );
    let check = |pw: &str| d.check_password(&sb, "p", "a", pw).map(|_| ());
    assert_eq!(check(&password()), Err(DirectoryError::BadCredential));
    assert_eq!(check(&own), Err(DirectoryError::NotConfirmed));
}

#[test]
fn codes_work_once_expire_and_stop_after_wrong_guesses() {
    let (host, d, sb) = setup();
    let code = d.issue_code(&sb, "p", "a", "confirm", 60).unwrap();
    d.redeem_code(&sb, "p", "a", "confirm", &code).unwrap();
    assert_eq!(
        d.redeem_code(&sb, "p", "a", "confirm", &code),
        Err(DirectoryError::CodeExpired)
    );

    let code = d.issue_code(&sb, "p", "a", "confirm", 60).unwrap();
    advance(&host, 61);
    assert_eq!(
        d.redeem_code(&sb, "p", "a", "confirm", &code),
        Err(DirectoryError::CodeExpired)
    );

    let code = d.issue_code(&sb, "p", "a", "reset", 60).unwrap();
    let wrong = if code == "000000" { "111111" } else { "000000" };
    for _ in 0..MAX_CODE_ATTEMPTS {
        assert_eq!(
            d.redeem_code(&sb, "p", "a", "reset", wrong),
            Err(DirectoryError::CodeMismatch)
        );
    }
    assert_eq!(
        d.redeem_code(&sb, "p", "a", "reset", &code),
        Err(DirectoryError::CodeExpired)
    );
}

#[test]
fn grants_stay_in_their_pool_kind_and_sandbox() {
    let (host, d, sb) = setup();
    let t = d
        .issue_grant(&sb, "p", "refresh", "a", Value::Null, 60)
        .unwrap();
    let other = SandboxId("other".into());
    assert!(d.grant(&sb, "p", "refresh", &t).is_some());
    assert!(d.grant(&sb, "q", "refresh", &t).is_none());
    assert!(d.grant(&sb, "p", "code", &t).is_none());
    assert!(d.grant(&other, "p", "refresh", &t).is_none());
    assert!(d.take_grant(&sb, "p", "refresh", &t).is_some());
    assert!(d.take_grant(&sb, "p", "refresh", &t).is_none());

    let t = d
        .issue_grant(&sb, "p", "refresh", "a", Value::Null, 60)
        .unwrap();
    d.revoke_user(&sb, "p", "a");
    assert!(d.grant(&sb, "p", "refresh", &t).is_none());

    let t = d
        .issue_grant(&sb, "p", "refresh", "a", Value::Null, 60)
        .unwrap();
    advance(&host, 61);
    assert!(d.grant(&sb, "p", "refresh", &t).is_none());
}

#[test]
fn deleting_a_pool_removes_its_contents_and_index() {
    let (host, d, sb) = setup();
    let pool = Pool {
        id: "p".into(),
        name: "n".into(),
        created: 0,
        updated: 0,
        policy: PasswordPolicy {
            min_length: 8,
            lowercase: true,
            uppercase: true,
            numbers: true,
            symbols: true,
        },
        settings: Value::Null,
    };
    let sb2 = SandboxId("s2".into());
    d.create_pool(&sb2, &pool).unwrap();
    assert_eq!(sandbox_of(&host, "p"), Some(sb2.clone()));
    d.create_user(&sb2, "p", &user("a")).unwrap();
    assert!(d.pool(&sb, "p").is_err());
    assert!(d.user(&sb, "p", "a").is_err());
    d.delete_pool(&sb2, "p").unwrap();
    assert!(d.users(&sb2, "p").is_empty());
    assert_eq!(sandbox_of(&host, "p"), None);
    let good = password();
    assert!(pool.policy.check(&good).is_ok());
    assert!(pool.policy.check(&good.to_lowercase()).is_err());
}
