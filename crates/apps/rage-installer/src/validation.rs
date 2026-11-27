//! Account and hostname validation and auto-suggestion rules for `rage-installer`.

use std::fs;

fn is_lower_alnum(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit()
}

/// A login name `useradd` accepts with its default rules (lowercase only, max 32 chars).
pub fn is_valid_user_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 32 {
        return false;
    }
    let Some(first) = name.chars().next() else {
        return false;
    };
    if !first.is_ascii_lowercase() && first != '_' {
        return false;
    }
    name.chars()
        .all(|c| is_lower_alnum(c) || c == '_' || c == '-')
}

/// One label of a hostname: ASCII letters, digits, and inner hyphens (1..=63 chars).
pub fn is_valid_host_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 63 || name.starts_with('-') || name.ends_with('-') {
        return false;
    }
    name.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// First whitespace-separated word of `full_name` in lowercase when plain ASCII alnum.
pub fn suggested_user_name(full_name: &str) -> String {
    let Some(first_word) = full_name.split_whitespace().next() else {
        return String::new();
    };
    let mut name = String::with_capacity(first_word.len());
    for c in first_word.chars() {
        let lower = c.to_ascii_lowercase();
        if !is_lower_alnum(lower) {
            return String::new();
        }
        name.push(lower);
    }
    if is_valid_user_name(&name) {
        name
    } else {
        String::new()
    }
}

/// Suggests `<user>-pc` sanitized to valid hostname characters.
pub fn suggested_host_name(user_name: &str) -> String {
    if user_name.is_empty() {
        return String::new();
    }
    let mut name: String = user_name
        .chars()
        .filter(|&c| is_lower_alnum(c) || c == '-')
        .collect();
    while name.starts_with('-') {
        name.remove(0);
    }
    if name.is_empty() {
        return String::new();
    }
    name.truncate(60);
    format!("{name}-pc")
}

/// Returns true if `name` is already taken by a system account in `/etc/passwd` (`uid < 1000` or `65534`).
pub fn is_system_account(name: &str) -> bool {
    let Ok(passwd) = fs::read_to_string("/etc/passwd") else {
        return false;
    };
    is_system_account_in(name, &passwd)
}

pub fn is_system_account_in(name: &str, passwd: &str) -> bool {
    for line in passwd.lines() {
        let mut fields = line.split(':');
        let Some(user) = fields.next() else {
            continue;
        };
        if user != name {
            continue;
        }
        let _pw = fields.next();
        let Some(uid_str) = fields.next() else {
            continue;
        };
        let Ok(uid) = uid_str.parse::<u32>() else {
            return true;
        };
        return uid < 1000 || uid == 65534;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_and_suggests_usernames_and_hostnames() {
        assert!(is_valid_user_name("alex"));
        assert!(is_valid_user_name("_admin-1"));
        assert!(!is_valid_user_name("Alex"));
        assert!(!is_valid_user_name("1alex"));
        assert!(!is_valid_user_name(""));

        assert!(is_valid_host_name("alex-pc"));
        assert!(!is_valid_host_name("-alex"));
        assert!(!is_valid_host_name("alex-"));
        assert!(!is_valid_host_name("alex_pc"));

        assert_eq!(suggested_user_name("Alex Smith"), "alex");
        assert_eq!(suggested_user_name("Алексей"), "");
        assert_eq!(suggested_host_name("alex_1"), "alex1-pc");
        assert_eq!(suggested_host_name("_root"), "root-pc");
    }

    #[test]
    fn detects_system_accounts() {
        let sample = "root:x:0:0::/root:/bin/bash\ngreeter:x:970:970::/:/sbin/nologin\nanc:x:1000:1000::/home/anc:/bin/bash\nnobody:x:65534:65534::/:/sbin/nologin\n";
        assert!(is_system_account_in("root", sample));
        assert!(is_system_account_in("greeter", sample));
        assert!(is_system_account_in("nobody", sample));
        assert!(!is_system_account_in("anc", sample));
        assert!(!is_system_account_in("newuser", sample));
    }
}
