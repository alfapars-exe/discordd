//! models.CreateUserRequest / LoginRequest validation, models.ValidateNewPassword
//! and pkg.ContainsSteeringChars.

/// pkg.isSteeringChar: Cc, Cf, U+2028 and U+2029.
pub fn is_steering_char(c: char) -> bool {
    let cp = c as u32;
    c.is_control()
        || cp == 0x2028
        || cp == 0x2029
        || crate::unicode_cf::CF
            .binary_search_by(|&(lo, hi)| {
                if hi < cp {
                    std::cmp::Ordering::Less
                } else if lo > cp {
                    std::cmp::Ordering::Greater
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .is_ok()
}

pub fn contains_steering_chars(s: &str) -> bool {
    s.chars().any(is_steering_char)
}

/// models.ValidateNewPassword. Strings here are always valid UTF-8 (the JSON
/// decoder replaced bad bytes), so Go's UTF-8 check cannot fail.
pub fn validate_new_password(password: &str) -> Result<(), &'static str> {
    if password.chars().count() < 8 {
        return Err("password must be at least 8 characters");
    }
    if password.len() > 72 {
        return Err("password must be at most 72 UTF-8 bytes");
    }
    Ok(())
}

/// `^[a-zA-Z0-9._%+\-]+@[a-zA-Z0-9.\-]+\.[a-zA-Z]{2,}$` without a regex engine:
/// the local part cannot contain '@', and the top-level label cannot contain
/// '.', so it is whatever follows the last dot.
pub fn email_matches(email: &str) -> bool {
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    let local_ok = !local.is_empty()
        && local
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._%+-".contains(&c));
    let Some((head, tld)) = domain.rsplit_once('.') else {
        return false;
    };
    local_ok
        && !head.is_empty()
        && head
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-')
        && tld.len() >= 2
        && tld.bytes().all(|c| c.is_ascii_alphabetic())
}

pub struct NewUser {
    pub username: String,
    pub password: String,
    pub display_name: String,
    pub email: String,
}

/// CreateUserRequest.Validate, trimming as Go does.
pub fn validate_new_user(mut r: NewUser) -> Result<NewUser, &'static str> {
    r.username = r.username.trim().to_string();
    let len = r.username.chars().count();
    if !(3..=32).contains(&len) {
        return Err("username must be between 3 and 32 characters");
    }
    if !r
        .username
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || c == b'_')
    {
        return Err("username can only contain letters, numbers, and underscores");
    }
    validate_new_password(&r.password)?;
    r.display_name = r.display_name.trim().to_string();
    if r.display_name.chars().count() > 32 {
        return Err("display name must be at most 32 characters");
    }
    if contains_steering_chars(&r.display_name) {
        return Err("display name contains disallowed control or formatting characters");
    }
    r.email = r.email.trim().to_string();
    if r.email.is_empty() {
        return Err("email is required");
    }
    if !email_matches(&r.email) {
        return Err("invalid email format");
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn email_rule() {
        for ok in ["a@b.cd", "x.y+z@mail.example.org", "a_b%c@d-e.fg"] {
            assert!(email_matches(ok), "{ok}");
        }
        for bad in [
            "", "a@b", "a@b.c", "@b.cd", "a@.cd", "a@b.c1", "a b@c.de", "a@b@c.de", "a@b.cd\n",
        ] {
            assert!(!email_matches(bad), "{bad:?}");
        }
        // The domain part may itself end in a dot before the TLD dot.
        assert!(email_matches("a@b..cd"));
    }

    #[test]
    fn steering_chars() {
        assert!(contains_steering_chars("a\u{200B}b"));
        assert!(contains_steering_chars("a\u{202E}b"));
        assert!(contains_steering_chars("\u{2028}"));
        assert!(contains_steering_chars("\u{85}"));
        assert!(contains_steering_chars("\u{E0001}"));
        assert!(!contains_steering_chars("Ayşe Öz 🎉"));
    }

    #[test]
    fn new_user_messages() {
        let user = |u: &str, p: &str, d: &str, e: &str| NewUser {
            username: u.into(),
            password: p.into(),
            display_name: d.into(),
            email: e.into(),
        };
        let err = |u| validate_new_user(u).err().unwrap();
        assert_eq!(
            err(user("ab", "password1", "", "a@b.cd")),
            "username must be between 3 and 32 characters"
        );
        assert_eq!(
            err(user("ab-c", "password1", "", "a@b.cd")),
            "username can only contain letters, numbers, and underscores"
        );
        assert_eq!(
            err(user("abc", "short", "", "a@b.cd")),
            "password must be at least 8 characters"
        );
        assert_eq!(
            err(user("abc", &"é".repeat(37), "", "a@b.cd")),
            "password must be at most 72 UTF-8 bytes"
        );
        assert_eq!(err(user("abc", "password1", "", "  ")), "email is required");
        let ok = validate_new_user(user(" abc ", "password1", " Name ", " a@b.cd "))
            .ok()
            .unwrap();
        assert_eq!(
            (
                ok.username.as_str(),
                ok.display_name.as_str(),
                ok.email.as_str()
            ),
            ("abc", "Name", "a@b.cd")
        );
    }
}
