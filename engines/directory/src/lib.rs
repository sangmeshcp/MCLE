//! End-user directory: pools of users, groups and clients, with password verifiers, one-time
//! codes and opaque grants (authorization codes, refresh tokens, challenge sessions).
//!
//! A pool is whatever a facade calls its unit of isolation. Nothing is shared between pools or
//! sandboxes. Codes and grants are stored hashed and expire on the MCLE clock.

#![forbid(unsafe_code)]

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use mcle_sdk::{Engine, Host, SandboxId, Store};
use ring::rand::{SecureRandom, SystemRandom};
use ring::{digest, hmac, pbkdf2};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;
use std::sync::Mutex;

const POOLS: &str = "directory-pools";
const USERS: &str = "directory-users";
const GROUPS: &str = "directory-groups";
const CLIENTS: &str = "directory-clients";
const CODES: &str = "directory-codes";
const GRANTS: &str = "directory-grants";
/// Which sandbox a public identifier was created in, for calls that carry no credential.
const INDEX: &str = "directory-index";
/// The partition holding [`INDEX`]; not a sandbox a request can be in by accident.
const INDEX_PARTITION: &str = "_directory-index";

const ITERATIONS: NonZeroU32 = match NonZeroU32::new(10_000) {
    Some(n) => n,
    None => NonZeroU32::MIN,
};
pub const MAX_PASSWORD_LEN: usize = 256;
/// Wrong guesses after which a one-time code stops working.
const MAX_CODE_ATTEMPTS: u8 = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DirectoryError {
    PoolNotFound,
    UserNotFound,
    UserExists,
    GroupNotFound,
    GroupExists,
    ClientNotFound,
    BadCredential,
    NotConfirmed,
    Disabled,
    PolicyViolation(String),
    CodeExpired,
    CodeMismatch,
    Internal(String),
}

type Result<T> = std::result::Result<T, DirectoryError>;

fn internal(e: mcle_sdk::CloudError) -> DirectoryError {
    DirectoryError::Internal(e.message)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Pool {
    pub id: String,
    pub name: String,
    pub created: i64,
    pub updated: i64,
    pub policy: PasswordPolicy,
    /// The facade's own settings.
    pub settings: Value,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasswordPolicy {
    pub min_length: usize,
    pub lowercase: bool,
    pub uppercase: bool,
    pub numbers: bool,
    pub symbols: bool,
}

impl PasswordPolicy {
    pub fn check(&self, password: &str) -> Result<()> {
        let has = |f: fn(char) -> bool| password.chars().any(f);
        let fail = |m: &str| Err(DirectoryError::PolicyViolation(m.to_string()));
        if password.chars().count() < self.min_length {
            return fail("Password not long enough");
        }
        if password.len() > MAX_PASSWORD_LEN {
            return fail("Password too long");
        }
        if self.lowercase && !has(|c| c.is_ascii_lowercase()) {
            return fail("Password must have lowercase characters");
        }
        if self.uppercase && !has(|c| c.is_ascii_uppercase()) {
            return fail("Password must have uppercase characters");
        }
        if self.numbers && !has(|c| c.is_ascii_digit()) {
            return fail("Password must have numeric characters");
        }
        if self.symbols && !has(|c| c.is_ascii_punctuation() || c == ' ') {
            return fail("Password must have symbol characters");
        }
        Ok(())
    }
}

/// A salted PBKDF2-HMAC-SHA256 hash.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PasswordHash {
    salt: String,
    hash: String,
}

impl PasswordHash {
    pub fn new(password: &str) -> Result<Self> {
        let mut salt = [0u8; 16];
        fill(&mut salt)?;
        let mut out = [0u8; 32];
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA256,
            ITERATIONS,
            &salt,
            password.as_bytes(),
            &mut out,
        );
        Ok(PasswordHash {
            salt: URL_SAFE_NO_PAD.encode(salt),
            hash: URL_SAFE_NO_PAD.encode(out),
        })
    }

    /// Constant-time in the password's hash.
    pub fn verify(&self, password: &str) -> bool {
        let (Ok(salt), Ok(hash)) = (
            URL_SAFE_NO_PAD.decode(&self.salt),
            URL_SAFE_NO_PAD.decode(&self.hash),
        ) else {
            return false;
        };
        password.len() <= MAX_PASSWORD_LEN
            && pbkdf2::verify(
                pbkdf2::PBKDF2_HMAC_SHA256,
                ITERATIONS,
                &salt,
                password.as_bytes(),
                &hash,
            )
            .is_ok()
    }
}

/// What an SRP exchange needs instead of the password. The group and hash labels are the
/// facade's; the engine only keeps the numbers (hex).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SrpVerifier {
    pub salt: String,
    pub verifier: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UserStatus {
    #[default]
    Unconfirmed,
    Confirmed,
    ResetRequired,
    ForceChangePassword,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Totp {
    /// Base32 secret.
    pub secret: String,
    pub verified: bool,
    /// The last time step a code was accepted for, so a code works once.
    pub last_step: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct User {
    /// Stable subject identifier.
    pub id: String,
    pub username: String,
    pub attributes: BTreeMap<String, String>,
    pub password: Option<PasswordHash>,
    pub srp: Option<SrpVerifier>,
    pub status: UserStatus,
    /// When a temporary password stops working.
    pub password_expires: Option<i64>,
    pub enabled: bool,
    pub groups: BTreeSet<String>,
    /// The working authenticator.
    pub totp: Option<Totp>,
    /// The secret of an enrolment that no code has confirmed yet.
    pub totp_pending: Option<String>,
    pub mfa_enabled: bool,
    pub created: i64,
    pub updated: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Group {
    pub name: String,
    pub description: Option<String>,
    pub role_arn: Option<String>,
    pub precedence: Option<i64>,
    pub created: i64,
    pub updated: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Client {
    pub id: String,
    pub pool: String,
    pub name: String,
    /// Kept readable where the cloud returns it again and keys HMACs with it.
    pub secret: Option<String>,
    pub created: i64,
    pub updated: i64,
    pub settings: Value,
}

/// A stored code or grant. The value itself is never kept, only its hash.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Grant {
    pub username: String,
    pub data: Value,
    pub issued: i64,
    pub expires: i64,
}

#[derive(Clone, Serialize, Deserialize)]
struct Code {
    hash: String,
    expires: i64,
    attempts: u8,
}

fn fill(out: &mut [u8]) -> Result<()> {
    SystemRandom::new()
        .fill(out)
        .map_err(|_| DirectoryError::Internal("system RNG failed".into()))
}

/// The name of the signing key of a pool's tokens. Pools of equal name in two sandboxes do not
/// share one.
pub fn signer_name(sb: &SandboxId, pool: &str) -> String {
    format!("directory/{}/{pool}", sb.0)
}

/// Compares two secrets without revealing through timing where they differ.
pub fn secret_eq(a: &str, b: &str) -> bool {
    let Ok(key) = hmac::Key::generate(hmac::HMAC_SHA256, &SystemRandom::new()) else {
        return false;
    };
    let tag = hmac::sign(&key, a.as_bytes());
    hmac::verify(&key, b.as_bytes(), tag.as_ref()).is_ok()
}

fn sha(value: &str) -> String {
    URL_SAFE_NO_PAD.encode(digest::digest(&digest::SHA256, value.as_bytes()))
}

fn at(pool: &str, name: &str) -> String {
    format!("{pool}/{name}")
}

fn lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

fn index_partition() -> SandboxId {
    SandboxId(INDEX_PARTITION.to_string())
}

/// The sandbox in which the pool, client or key called `public_id` was registered.
pub fn sandbox_of(host: &Host, public_id: &str) -> Option<SandboxId> {
    Store::<String>::new(host.state.clone(), INDEX)
        .get(&index_partition(), public_id)
        .map(SandboxId)
}

#[derive(Clone)]
pub struct Directory {
    host: Host,
}

impl Engine for Directory {
    fn name(&self) -> &'static str {
        "directory"
    }
}

impl Directory {
    pub fn new(host: &Host) -> Self {
        Directory { host: host.clone() }
    }

    fn store<T: Serialize + serde::de::DeserializeOwned>(&self, ns: &'static str) -> Store<T> {
        Store::new(self.host.state.clone(), ns)
    }

    pub fn now(&self) -> i64 {
        self.host.clock.now().unix_timestamp()
    }

    /// Records that `public_id` belongs to `sb`, see [`sandbox_of`].
    pub fn register(&self, sb: &SandboxId, public_id: &str) {
        let _ = self
            .store::<String>(INDEX)
            .put(&index_partition(), public_id, &sb.0);
    }

    fn unregister(&self, public_id: &str) {
        self.store::<String>(INDEX)
            .delete(&index_partition(), public_id);
    }

    pub fn create_pool(&self, sb: &SandboxId, pool: &Pool) -> Result<()> {
        if !self
            .store(POOLS)
            .insert_new(sb, &pool.id, pool)
            .map_err(internal)?
        {
            return Err(DirectoryError::Internal("pool id already in use".into()));
        }
        self.register(sb, &pool.id);
        Ok(())
    }

    pub fn pool(&self, sb: &SandboxId, id: &str) -> Result<Pool> {
        self.store(POOLS)
            .get(sb, id)
            .ok_or(DirectoryError::PoolNotFound)
    }

    pub fn save_pool(&self, sb: &SandboxId, pool: &Pool) -> Result<()> {
        self.store(POOLS).put(sb, &pool.id, pool).map_err(internal)
    }

    pub fn pools(&self, sb: &SandboxId) -> Vec<Pool> {
        self.store(POOLS)
            .list(sb, "")
            .into_iter()
            .map(|e| e.1)
            .collect()
    }

    /// Deletes a pool with everything in it.
    pub fn delete_pool(&self, sb: &SandboxId, id: &str) -> Result<()> {
        self.store::<Pool>(POOLS)
            .delete(sb, id)
            .ok_or(DirectoryError::PoolNotFound)?;
        self.unregister(id);
        for c in self.clients(sb, id) {
            let _ = self.delete_client(sb, id, &c.id);
        }
        let prefix = at(id, "");
        for ns in [USERS, GROUPS, CODES, GRANTS] {
            for (k, _) in self.host.state.list(ns, sb, &prefix) {
                self.host.state.delete(ns, sb, &k);
            }
        }
        Ok(())
    }

    /// `UserExists` when the pool already has the username.
    pub fn create_user(&self, sb: &SandboxId, pool: &str, user: &User) -> Result<()> {
        match self
            .store(USERS)
            .insert_new(sb, &at(pool, &user.username), user)
            .map_err(internal)?
        {
            true => Ok(()),
            false => Err(DirectoryError::UserExists),
        }
    }

    pub fn user(&self, sb: &SandboxId, pool: &str, username: &str) -> Result<User> {
        self.store(USERS)
            .get(sb, &at(pool, username))
            .ok_or(DirectoryError::UserNotFound)
    }

    pub fn save_user(&self, sb: &SandboxId, pool: &str, user: &User) -> Result<()> {
        self.store(USERS)
            .put(sb, &at(pool, &user.username), user)
            .map_err(internal)
    }

    pub fn users(&self, sb: &SandboxId, pool: &str) -> Vec<User> {
        self.store(USERS)
            .list(sb, &at(pool, ""))
            .into_iter()
            .map(|e| e.1)
            .collect()
    }

    /// Removes the user with their codes and grants.
    pub fn delete_user(&self, sb: &SandboxId, pool: &str, username: &str) -> Result<()> {
        self.store::<User>(USERS)
            .delete(sb, &at(pool, username))
            .ok_or(DirectoryError::UserNotFound)?;
        self.revoke_user(sb, pool, username);
        for (k, _) in self
            .host
            .state
            .list(CODES, sb, &at(pool, &format!("{username}\n")))
        {
            self.host.state.delete(CODES, sb, &k);
        }
        Ok(())
    }

    /// Checks a password. The user's state is reported only to a caller who knows it.
    pub fn check_password(
        &self,
        sb: &SandboxId,
        pool: &str,
        username: &str,
        password: &str,
    ) -> Result<User> {
        let user = self.user(sb, pool, username)?;
        if !user.password.as_ref().is_some_and(|h| h.verify(password)) {
            return Err(DirectoryError::BadCredential);
        }
        if !user.enabled {
            return Err(DirectoryError::Disabled);
        }
        if user.status == UserStatus::Unconfirmed {
            return Err(DirectoryError::NotConfirmed);
        }
        Ok(user)
    }

    pub fn create_group(&self, sb: &SandboxId, pool: &str, group: &Group) -> Result<()> {
        match self
            .store(GROUPS)
            .insert_new(sb, &at(pool, &group.name), group)
            .map_err(internal)?
        {
            true => Ok(()),
            false => Err(DirectoryError::GroupExists),
        }
    }

    pub fn group(&self, sb: &SandboxId, pool: &str, name: &str) -> Result<Group> {
        self.store(GROUPS)
            .get(sb, &at(pool, name))
            .ok_or(DirectoryError::GroupNotFound)
    }

    pub fn save_group(&self, sb: &SandboxId, pool: &str, group: &Group) -> Result<()> {
        self.store(GROUPS)
            .put(sb, &at(pool, &group.name), group)
            .map_err(internal)
    }

    pub fn groups(&self, sb: &SandboxId, pool: &str) -> Vec<Group> {
        self.store(GROUPS)
            .list(sb, &at(pool, ""))
            .into_iter()
            .map(|e| e.1)
            .collect()
    }

    pub fn delete_group(&self, sb: &SandboxId, pool: &str, name: &str) -> Result<()> {
        self.store::<Group>(GROUPS)
            .delete(sb, &at(pool, name))
            .ok_or(DirectoryError::GroupNotFound)?;
        for mut user in self.users(sb, pool) {
            if user.groups.remove(name) {
                self.save_user(sb, pool, &user)?;
            }
        }
        Ok(())
    }

    pub fn save_client(&self, sb: &SandboxId, client: &Client) -> Result<()> {
        self.store(CLIENTS)
            .put(sb, &client.id, client)
            .map_err(internal)?;
        self.register(sb, &client.id);
        Ok(())
    }

    pub fn client(&self, sb: &SandboxId, id: &str) -> Result<Client> {
        self.store(CLIENTS)
            .get(sb, id)
            .ok_or(DirectoryError::ClientNotFound)
    }

    pub fn clients(&self, sb: &SandboxId, pool: &str) -> Vec<Client> {
        self.store::<Client>(CLIENTS)
            .list(sb, "")
            .into_iter()
            .map(|e| e.1)
            .filter(|c| c.pool == pool)
            .collect()
    }

    pub fn delete_client(&self, sb: &SandboxId, pool: &str, id: &str) -> Result<()> {
        if self.client(sb, id)?.pool != pool {
            return Err(DirectoryError::ClientNotFound);
        }
        self.store::<Client>(CLIENTS).delete(sb, id);
        self.unregister(id);
        Ok(())
    }

    /// A six-digit code for `purpose`, replacing an earlier one.
    pub fn issue_code(
        &self,
        sb: &SandboxId,
        pool: &str,
        username: &str,
        purpose: &str,
        ttl_secs: i64,
    ) -> Result<String> {
        let code = self.host.ids.pick_alphabet(6, b"0123456789");
        let key = at(pool, &format!("{username}\n{purpose}"));
        let record = Code {
            hash: sha(&code),
            expires: self.now() + ttl_secs,
            attempts: 0,
        };
        self.store(CODES).put(sb, &key, &record).map_err(internal)?;
        Ok(code)
    }

    /// Spends a code: it works once, before it expires, and a few wrong guesses destroy it.
    pub fn redeem_code(
        &self,
        sb: &SandboxId,
        pool: &str,
        username: &str,
        purpose: &str,
        code: &str,
    ) -> Result<()> {
        let key = at(pool, &format!("{username}\n{purpose}"));
        let _guard = lock();
        let codes = self.store::<Code>(CODES);
        let Some(mut record) = codes.get(sb, &key) else {
            return Err(DirectoryError::CodeExpired);
        };
        if record.expires <= self.now() {
            codes.delete(sb, &key);
            return Err(DirectoryError::CodeExpired);
        }
        if !secret_eq(&record.hash, &sha(code)) {
            record.attempts += 1;
            if record.attempts >= MAX_CODE_ATTEMPTS {
                codes.delete(sb, &key);
            } else {
                codes.put(sb, &key, &record).map_err(internal)?;
            }
            return Err(DirectoryError::CodeMismatch);
        }
        codes.delete(sb, &key);
        Ok(())
    }

    /// A new unguessable value of `kind` standing for `username` and `data`.
    pub fn issue_grant(
        &self,
        sb: &SandboxId,
        pool: &str,
        kind: &str,
        username: &str,
        data: Value,
        ttl_secs: i64,
    ) -> Result<String> {
        let mut raw = [0u8; 48];
        fill(&mut raw)?;
        let token = URL_SAFE_NO_PAD.encode(raw);
        let now = self.now();
        let grant = Grant {
            username: username.to_string(),
            data,
            issued: now,
            expires: now + ttl_secs,
        };
        let key = at(pool, &format!("{kind}/{}", sha(&token)));
        self.store(GRANTS).put(sb, &key, &grant).map_err(internal)?;
        Ok(token)
    }

    /// The live grant behind `token`, if it is one of `kind` from this pool.
    pub fn grant(&self, sb: &SandboxId, pool: &str, kind: &str, token: &str) -> Option<Grant> {
        let key = at(pool, &format!("{kind}/{}", sha(token)));
        self.store::<Grant>(GRANTS)
            .get(sb, &key)
            .filter(|g| g.expires > self.now())
    }

    /// [`Directory::grant`] for a value that works once.
    pub fn take_grant(&self, sb: &SandboxId, pool: &str, kind: &str, token: &str) -> Option<Grant> {
        let key = at(pool, &format!("{kind}/{}", sha(token)));
        self.store::<Grant>(GRANTS)
            .delete(sb, &key)
            .filter(|g| g.expires > self.now())
    }

    pub fn revoke_grant(&self, sb: &SandboxId, pool: &str, kind: &str, token: &str) {
        let key = at(pool, &format!("{kind}/{}", sha(token)));
        self.store::<Grant>(GRANTS).delete(sb, &key);
    }

    /// Revokes every grant of a user.
    pub fn revoke_user(&self, sb: &SandboxId, pool: &str, username: &str) {
        let grants = self.store::<Grant>(GRANTS);
        for (k, g) in grants.list(sb, &at(pool, "")) {
            if g.username == username {
                grants.delete(sb, &k);
            }
        }
    }
}

#[cfg(test)]
mod tests;
