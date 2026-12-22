//! Addresses and the header-injection checks every structured field passes.

use crate::MailError;

/// Longest address accepted: RFC 5321 path plus room for a display name.
const MAX_ADDRESS: usize = 998;

/// Rejects the bytes that would let a value add headers or recipients of its own.
pub fn check_field(what: &str, value: &str) -> Result<(), MailError> {
    if value.contains(['\r', '\n', '\0']) {
        return Err(MailError::Invalid(format!(
            "{what} must not contain CR, LF or NUL"
        )));
    }
    Ok(())
}

pub fn check_header_name(name: &str) -> Result<(), MailError> {
    if name.is_empty()
        || name.len() > 126
        || !name.bytes().all(|b| (33..=126).contains(&b) && b != b':')
    {
        return Err(MailError::Invalid(format!("illegal header name `{name}`")));
    }
    Ok(())
}

/// The mailbox of `Name <local@domain>` or a bare `local@domain`.
pub fn mailbox_of(address: &str) -> &str {
    let a = address.trim();
    match (a.rfind('<'), a.ends_with('>')) {
        (Some(i), true) => a[i + 1..a.len() - 1].trim(),
        _ => a,
    }
}

/// The mailbox of a well-formed address, or why it is not one.
pub fn check_address(address: &str) -> Result<String, MailError> {
    check_field("an email address", address)?;
    let bad = || MailError::InvalidAddress(address.chars().take(200).collect());
    if address.len() > MAX_ADDRESS {
        return Err(bad());
    }
    let mailbox = mailbox_of(address);
    let Some((local, domain)) = mailbox.rsplit_once('@') else {
        return Err(bad());
    };
    let ok = !local.is_empty()
        && !domain.is_empty()
        && mailbox.len() <= 320
        && !mailbox
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "<>,;".contains(c))
        && !domain.contains('@');
    if !ok {
        return Err(bad());
    }
    Ok(mailbox.to_string())
}

/// Splits an address list at the commas outside quotes and angle brackets.
pub fn split_list(list: &str) -> Vec<String> {
    let mut out = Vec::new();
    let (mut quoted, mut angled, mut escaped) = (false, false, false);
    let mut current = String::new();
    for c in list.chars() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '<' if !quoted => angled = true,
            '>' if !quoted => angled = false,
            ',' | ';' if !quoted && !angled => {
                out.push(std::mem::take(&mut current));
                continue;
            }
            _ => {}
        }
        current.push(c);
    }
    out.push(current);
    out.into_iter()
        .map(|a| a.trim().to_string())
        .filter(|a| !a.is_empty())
        .collect()
}
