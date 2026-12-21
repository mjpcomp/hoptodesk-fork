enum Step {
    Replace(usize, String),
    Keep(usize),
}

fn replace_all(line: &str, find: impl Fn(&str, usize) -> Option<Step>) -> String {
    let mut out = String::with_capacity(line.len());
    let mut at = 0;
    while at < line.len() {
        match find(line, at) {
            Some(Step::Replace(end, text)) => {
                out.push_str(&text);
                at = end;
            }
            Some(Step::Keep(end)) if end > at => {
                out.push_str(&line[at..end]);
                at = end;
            }
            _ => {
                let ch = line[at..].chars().next().unwrap_or_default();
                out.push(ch);
                at += ch.len_utf8().max(1);
            }
        }
    }
    out
}

fn is_word(c: char) -> bool {
    c == '_' || c.is_alphabetic() || c.is_ascii_digit()
}

fn fold(c: char) -> char {
    match c {
        '\u{17F}' => 's',
        '\u{212A}' => 'k',
        _ => c.to_ascii_lowercase(),
    }
}

fn starts_word(line: &str, at: usize) -> bool {
    line[at..].chars().next().map_or(false, is_word)
        && !line[..at].chars().next_back().map_or(false, is_word)
}

fn ends_word(line: &str, at: usize) -> bool {
    !line[at..].chars().next().map_or(false, is_word)
}

fn run(line: &str, from: usize, keep: impl Fn(char) -> bool) -> usize {
    line[from..]
        .char_indices()
        .find(|(_, c)| !keep(*c))
        .map_or(line.len(), |(i, _)| from + i)
}

fn ascii_run(line: &str, from: usize, keep: impl Fn(u8) -> bool) -> usize {
    line.as_bytes()[from..]
        .iter()
        .position(|b| !keep(*b))
        .map_or(line.len(), |i| from + i)
}

fn folded_prefix_end(line: &str, at: usize, word: &str) -> Option<usize> {
    let mut end = at;
    let mut chars = line[at..].chars();
    for w in word.chars() {
        let c = chars.next()?;
        if fold(c) != w {
            return None;
        }
        end += c.len_utf8();
    }
    Some(end)
}

fn quoted_end(line: &str, open: usize) -> Option<usize> {
    let mut chars = line[open + 1..].char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Some(open + 1 + i + 1),
            '\\' => match chars.next() {
                Some((_, '\n')) | None => return None,
                Some(_) => {}
            },
            _ => {}
        }
    }
    None
}

const SECRET_KEYS: [&str; 13] = [
    "username",
    "hostname",
    "user_name",
    "device_name",
    "peer_name",
    "my_name",
    "email",
    "password",
    "passwd",
    "pwd",
    "otp",
    "secret",
    "token",
];
const SECRET_KEY_ENDS: [&str; 4] = ["_token", "_key", "_password", "_secret"];

fn is_secret_key(key: &str) -> bool {
    SECRET_KEYS
        .iter()
        .any(|k| key.chars().map(fold).eq(k.chars()))
        || SECRET_KEY_ENDS.iter().any(|e| {
            key.chars()
                .rev()
                .map(fold)
                .take(e.len())
                .eq(e.chars().rev())
        })
}

fn secret_value_end(line: &str, at: usize) -> Option<usize> {
    let quoted = match line[at..].chars().next()? {
        '"' => quoted_end(line, at),
        '[' => line[at + 1..].find(']').map(|i| at + 1 + i + 1),
        _ => None,
    };
    quoted.or_else(|| {
        let end = run(line, at, |c| !c.is_whitespace() && !",;})]".contains(c));
        (end > at).then_some(end)
    })
}

fn field(line: &str, at: usize) -> Option<Step> {
    if !starts_word(line, at) {
        return None;
    }
    let key_end = run(line, at, |c| fold(c).is_ascii_lowercase() || c == '_');
    if key_end == at || !is_secret_key(&line[at..key_end]) {
        return None;
    }
    let sign = run(line, key_end, char::is_whitespace);
    if !matches!(line.as_bytes().get(sign), Some(b':' | b'=')) {
        return None;
    }
    let value = run(line, sign + 1, char::is_whitespace);
    let end = secret_value_end(line, value)?;
    Some(Step::Replace(end, format!("{}(removed)", &line[at..value])))
}

fn user_path(line: &str, at: usize) -> Option<Step> {
    if !matches!(line.as_bytes()[at], b'/' | b'\\') {
        return None;
    }
    let slashes = ["users", "home"]
        .iter()
        .find_map(|w| folded_prefix_end(line, at + 1, w))?;
    let user = ascii_run(line, slashes, |b| b == b'/' || b == b'\\');
    if user == slashes {
        return None;
    }
    let end = run(line, user, |c| {
        !c.is_whitespace() && !"\\/\"':;,".contains(c)
    });
    (end > user).then(|| Step::Replace(end, format!("{}(user)", &line[at..user])))
}

fn user_words(line: &str, at: usize) -> Option<Step> {
    if !starts_word(line, at) {
        return None;
    }
    let gap = ["with user", "of user", "for user"]
        .iter()
        .find_map(|w| folded_prefix_end(line, at, w))?;
    let name = run(line, gap, char::is_whitespace);
    if name == gap {
        return None;
    }
    let end = run(line, name, |c| !c.is_whitespace() && !",;:".contains(c));
    (end > name).then(|| Step::Replace(end, format!("{} (removed)", &line[at..gap])))
}

const SESSION_HEAD: &str = "WindowsSession { sid: ";
const SESSION_NAME: &str = ", name: ";

fn session_name(line: &str, at: usize) -> Option<Step> {
    if !line[at..].starts_with(SESSION_HEAD) {
        return None;
    }
    let digits = at + SESSION_HEAD.len();
    let sid_end = ascii_run(line, digits, |b| b.is_ascii_digit());
    if sid_end == digits || !line[sid_end..].starts_with(SESSION_NAME) {
        return None;
    }
    let open = sid_end + SESSION_NAME.len();
    if line.as_bytes().get(open) != Some(&b'"') {
        return None;
    }
    let end = quoted_end(line, open)?;
    Some(Step::Replace(end, format!("{}(removed)", &line[at..open])))
}

fn is_email_local(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-')
}

fn is_email_domain(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')
}

fn email(line: &str, at: usize) -> Option<Step> {
    let b = line.as_bytes();
    if !is_email_local(b[at]) {
        return None;
    }
    let local_end = ascii_run(line, at, is_email_local);
    if b.get(local_end) != Some(&b'@') {
        return Some(Step::Keep(local_end));
    }
    let host = local_end + 1;
    let host_end = ascii_run(line, host, is_email_domain);
    let end = (host + 1..host_end).rev().find_map(|dot| {
        if b[dot] != b'.' {
            return None;
        }
        let letters = ascii_run(line, dot + 1, |c| c.is_ascii_alphabetic()).min(host_end);
        (letters >= dot + 3).then_some(letters)
    });
    Some(match end {
        Some(end) => Step::Replace(end, "(email removed)".to_owned()),
        None => Step::Keep(local_end),
    })
}

fn ipv4(line: &str, at: usize) -> Option<Step> {
    if !starts_word(line, at) {
        return None;
    }
    let b = line.as_bytes();
    let mut parts = [0u32; 4];
    let mut pos = at;
    for (i, part) in parts.iter_mut().enumerate() {
        let end = ascii_run(line, pos, |c| c.is_ascii_digit());
        if end == pos || end - pos > 3 {
            return None;
        }
        *part = line[pos..end].parse().ok()?;
        pos = end;
        if i < 3 {
            if b.get(pos) != Some(&b'.') {
                return None;
            }
            pos += 1;
        }
    }
    if !ends_word(line, pos) {
        return None;
    }
    let keep = parts.iter().any(|p| *p > 255) || parts[0] == 127 || parts == [0, 0, 0, 0];
    Some(Step::Replace(
        pos,
        if keep {
            line[at..pos].to_owned()
        } else {
            format!("{}.{}.{}.x", parts[0], parts[1], parts[2])
        },
    ))
}

fn ipv6(line: &str, at: usize) -> Option<Step> {
    let b = line.as_bytes();
    let hex_end = |from: usize| ascii_run(line, from, |c| c.is_ascii_hexdigit()).min(from + 4);
    let mut pos = hex_end(at);
    let mut groups = 0;
    while groups < 7 && b.get(pos) == Some(&b':') {
        pos = hex_end(pos + 1);
        groups += 1;
    }
    if groups < 2 {
        return None;
    }
    let text = &line[at..pos];
    Some(Step::Replace(
        pos,
        match text.parse::<std::net::Ipv6Addr>() {
            Ok(ip) if !ip.is_loopback() && !ip.is_unspecified() => {
                let s = ip.segments();
                format!("{:x}:{:x}:{:x}::x", s[0], s[1], s[2])
            }
            _ => text.to_owned(),
        },
    ))
}

pub fn scrub(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        if line.contains("envs of user") {
            out.push_str("(line removed)\n");
            continue;
        }
        let line = replace_all(line, field);
        let line = replace_all(&line, user_path);
        let line = replace_all(&line, user_words);
        let line = replace_all(&line, session_name);
        let line = replace_all(&line, email);
        let line = replace_all(&line, ipv4);
        let line = replace_all(&line, ipv6);
        out.push_str(&line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::scrub;
    use regex::{Captures, Regex};

    struct Patterns {
        field: Regex,
        user_path: Regex,
        session_name: Regex,
        user_words: Regex,
        email: Regex,
        ipv4: Regex,
        ipv6: Regex,
    }

    fn patterns() -> &'static Patterns {
        static PATTERNS: std::sync::OnceLock<Patterns> = std::sync::OnceLock::new();
        PATTERNS.get_or_init(|| Patterns {
        field: Regex::new(
            r#"(?i)\b(username|hostname|user_name|device_name|peer_name|my_name|email|password|passwd|pwd|otp|secret|token|[a-z_]*_token|[a-z_]*_key|[a-z_]*_password|[a-z_]*_secret)(\s*[:=]\s*)("(?:[^"\\]|\\.)*"|\[[^\]]*\]|[^\s,;})\]]+)"#,
        )
        .unwrap(),
        user_path: Regex::new(r#"(?i)([\\/](?:Users|home)[\\/]+)([^\\/\s"':;,]+)"#).unwrap(),
        session_name: Regex::new(r#"(WindowsSession \{ sid: \d+, name: )"(?:[^"\\]|\\.)*""#).unwrap(),
        user_words: Regex::new(r"(?i)\b(with user|of user|for user)\s+[^\s,;:]+").unwrap(),
        email: Regex::new(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}").unwrap(),
        ipv4: Regex::new(r"\b(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})\b").unwrap(),
        ipv6: Regex::new(r"[0-9A-Fa-f]{0,4}(?::[0-9A-Fa-f]{0,4}){2,7}").unwrap(),
        })
    }

    fn regex_scrub(text: &str) -> String {
        let Patterns {
            field,
            user_path,
            session_name,
            user_words,
            email,
            ipv4,
            ipv6,
        } = patterns();
        let mut out = String::new();
        for line in text.split_inclusive('\n') {
            if line.contains("envs of user") {
                out.push_str("(line removed)\n");
                continue;
            }
            let line =
                field.replace_all(line, |c: &Captures| format!("{}{}(removed)", &c[1], &c[2]));
            let line = user_path.replace_all(&line, "${1}(user)");
            let line = user_words.replace_all(&line, "$1 (removed)");
            let line = session_name.replace_all(&line, "${1}(removed)");
            let line = email.replace_all(&line, "(email removed)");
            let line = ipv4.replace_all(&line, |c: &Captures| {
                let parts: Vec<u32> = (1..=4).filter_map(|i| c[i].parse().ok()).collect();
                if parts.len() != 4
                    || parts.iter().any(|p| *p > 255)
                    || parts[0] == 127
                    || parts == [0, 0, 0, 0]
                {
                    c[0].to_owned()
                } else {
                    format!("{}.{}.{}.x", parts[0], parts[1], parts[2])
                }
            });
            let line = ipv6.replace_all(&line, |c: &Captures| {
                match c[0].parse::<std::net::Ipv6Addr>() {
                    Ok(ip) if !ip.is_loopback() && !ip.is_unspecified() => {
                        let s = ip.segments();
                        format!("{:x}:{:x}:{:x}::x", s[0], s[1], s[2])
                    }
                    _ => c[0].to_owned(),
                }
            });
            out.push_str(&line);
        }
        out
    }

    const PIECES: &[&str] = &[
        "password",
        "PassWord",
        "passwd",
        "pwd",
        "otp",
        "OTP",
        "secret",
        "token",
        "_token",
        "user_name",
        "username",
        "hostname",
        "device_name",
        "peer_name",
        "my_name",
        "email",
        "device_key",
        "api_token",
        "x_password",
        "db_secret",
        "keys",
        "tokens",
        "key",
        "=",
        "==",
        ":",
        " ",
        "  ",
        "\t",
        "\"",
        "\\",
        "\\\"",
        "[",
        "]",
        ",",
        ";",
        "}",
        ")",
        "{",
        "(",
        "'",
        "demo",
        "DESKTOP-EXAMPLE",
        "user@example.com",
        "a@b.c",
        "a.b@c-d.org2",
        "x@y.zz.q",
        "@",
        ".",
        "-",
        "%",
        "+",
        "198.51.100.10",
        "203.0.113.45",
        "10.0.0",
        "256",
        "999",
        "1234",
        "127.0.0.1",
        "0.0.0.0",
        "1.2.3.4.5",
        "::1",
        "::",
        "fe80::1",
        "2001:db8:85a3::8a2e:370:7334",
        "abcde:1:2",
        "12:34:56",
        "1:2:3:4:5:6:7:8:9",
        "/Users/",
        "\\Users\\",
        "C:\\Users\\demo\\AppData",
        "/home/",
        "/HOME//",
        "/homes/",
        "with user",
        "of USER",
        "For User",
        "with users",
        "WindowsSession { sid: 1, name: ",
        "WindowsSession { sid: 12, name: \"x\\\"y\" }",
        "\"RDP: demo (running)\"",
        "é",
        "ß",
        "日本",
        "_",
        "1",
        "99",
        "abc",
        "Z",
        "\n",
        "envs of user",
    ];

    fn random_line(seed: &mut u64) -> String {
        let mut next = || {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 7;
            *seed ^= *seed << 17;
            *seed
        };
        let count = 1 + next() % 14;
        (0..count)
            .map(|_| PIECES[(next() % PIECES.len() as u64) as usize])
            .collect()
    }

    #[test]
    fn matches_the_regex_scrubber_on_random_lines() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        for _ in 0..20_000 {
            let line = random_line(&mut seed);
            assert_eq!(scrub(&line), regex_scrub(&line), "input: {:?}", line);
        }
    }

    #[test]
    fn removes_secrets_names_and_address_ends() {
        let line = r#"login {password: "a\"b", otp=123456, api_token: [1, 2], peer_name = DESKTOP-EXAMPLE} from 203.0.113.45 fe80::1:2:3 by user@example.com in /Users/example/Library for user demo, WindowsSession { sid: 3, name: "demo" }"#;
        assert_eq!(
            scrub(line),
            r#"login {password: (removed), otp=(removed), api_token: (removed), peer_name = (removed)} from 203.0.113.x fe80:0:0::x by (email removed) in /Users/(user)/Library for user (removed), WindowsSession { sid: 3, name: (removed) }"#
        );
        assert_eq!(scrub(line), regex_scrub(line));
    }
}
