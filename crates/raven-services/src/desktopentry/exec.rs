//! `Exec=` command-line parsing and process spawning.

use std::{
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
};

use super::error::LaunchError;

/// Parse an `Exec=` value into argv: handles double quotes + backslash
/// escapes, strips field codes (%f %F %u %U %i %c %k ...), turns `%%`
/// into `%`. (%i / %c are just dropped, not expanded.)
pub fn parse_exec(exec: &str) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    let (mut cur, mut in_tok, mut in_quotes) = (String::new(), false, false);
    let mut chars = exec.chars();

    while let Some(c) = chars.next() {
        match c {
            '\\' if in_quotes => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            '"' | '\'' => {
                in_quotes = !in_quotes;
                in_tok = true;
            }
            c if c.is_whitespace() && !in_quotes => {
                if in_tok {
                    tokens.push(std::mem::take(&mut cur));
                    in_tok = false;
                }
            }
            c => {
                cur.push(c);
                in_tok = true;
            }
        }
    }
    if in_tok {
        tokens.push(cur);
    }

    tokens
        .into_iter()
        .filter_map(|t| {
            let mut out = String::with_capacity(t.len());
            let mut it = t.chars().peekable();
            while let Some(c) = it.next() {
                if c != '%' {
                    out.push(c);
                    continue;
                }
                match it.peek() {
                    Some('%') => {
                        out.push('%');
                        it.next();
                    }
                    Some(n) if "fFuUdDnNickvm".contains(*n) => {
                        it.next();
                    }
                    _ => out.push('%'),
                }
            }
            (!out.is_empty()).then_some(out)
        })
        .collect()
}

/// Spawn a detached process: own process group (so it survives the shell),
/// stdio → null, and a tiny thread reaps the child so no zombies pile up.
pub fn spawn_process(
    command: &[String],
    cwd: Option<&Path>,
    terminal: bool,
) -> Result<(), LaunchError> {
    if command.is_empty() {
        return Err(LaunchError::EmptyCommand);
    }
    let mut argv: Vec<String> = Vec::with_capacity(command.len() + 2);
    if terminal {
        argv.push(std::env::var("TERMINAL").unwrap_or_else(|_| "xterm".into()));
        argv.push("-e".into());
    }
    argv.extend(command.iter().cloned());

    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let mut child = cmd.spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_parsing() {
        assert_eq!(parse_exec("firefox %u"), ["firefox"]);
        assert_eq!(
            parse_exec(r#"env FOO="a b" app --x %F"#),
            ["env", "FOO=a b", "app", "--x"]
        );
        assert_eq!(parse_exec("echo 100%%"), ["echo", "100%"]);
        assert_eq!(parse_exec("app --file=%f"), ["app", "--file="]);
        assert_eq!(parse_exec("env FOO='a b' app"), ["env", "FOO=a b", "app"]);
    }

    #[test]
    fn all_field_codes_are_stripped() {
        assert_eq!(
            parse_exec("app %f %F %u %U %d %D %n %N %v %m %i %c %k --flag"),
            ["app", "--flag"]
        );
        assert!(parse_exec("%u %F").is_empty());
        assert_eq!(parse_exec("app %x%"), ["app", "%x%"]);
    }

    #[test]
    fn exec_quotes_escapes_and_whitespace() {
        assert_eq!(parse_exec("  a   b  "), ["a", "b"]);
        assert_eq!(
            parse_exec(r#"app "one two" "say \"hi\"""#),
            ["app", "one two", r#"say "hi""#]
        );
        assert_eq!(parse_exec(r#"app "a\ b""#), ["app", "a b"]);
        assert_eq!(parse_exec("app \"oops"), ["app", "oops"]);
    }

    #[test]
    fn spawn_rejects_empty_command() {
        let err = spawn_process(&[], None, false).unwrap_err();
        assert!(matches!(err, LaunchError::EmptyCommand));
    }

    #[test]
    fn spawn_runs_detached_and_returns() {
        spawn_process(
            &["sh".into(), "-c".into(), "exit 0".into()],
            Some(Path::new("/tmp")),
            false,
        )
        .expect("spawn should succeed");
    }
}
