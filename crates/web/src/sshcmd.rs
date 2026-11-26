//! Understands an `ssh` command line well enough to check it and describe
//! it: where it connects, which ports it forwards, which options it sets.
//! The node runs `ssh` with exactly the arguments parsed here.

/// ssh(1) options that take an argument (OpenSSH 9).
const WITH_ARG: &str = "BbcDEeFIiJLlmOoPpQRSWw";
/// ssh(1) options that don't.
const FLAGS: &str = "46AaCfGgKkMNnqsTtVvXxYy";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Forward {
    /// -L: a port on the node reaches `target` as seen from the remote.
    Local { bind: Option<String>, port: String, target: String },
    /// -R: a port on the remote reaches `target` as seen from the node.
    Remote { bind: Option<String>, port: String, target: String },
    /// -D: a SOCKS proxy on the node.
    Dynamic { bind: Option<String>, port: String },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SshCmd {
    /// The arguments for `ssh`, without the program name.
    pub args: Vec<String>,
    pub destination: String,
    pub forwards: Vec<Forward>,
    pub jump: Option<String>,
    pub port: Option<String>,
    pub user: Option<String>,
    /// `-o` settings, as written.
    pub options: Vec<String>,
    /// A command to run instead of a shell.
    pub command: Vec<String>,
    /// -N: forward ports only, no shell.
    pub no_shell: bool,
}

/// Splits like a POSIX shell would (quotes and backslashes), without any
/// expansion.
pub fn split(line: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => cur.push(c),
                        None => return Err("unterminated ' quote".into()),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(c @ ('"' | '\\' | '$' | '`')) => cur.push(c),
                            Some(c) => {
                                cur.push('\\');
                                cur.push(c);
                            }
                            None => return Err("unterminated \" quote".into()),
                        },
                        Some(c) => cur.push(c),
                        None => return Err("unterminated \" quote".into()),
                    }
                }
            }
            '\\' => {
                in_word = true;
                match chars.next() {
                    Some(c) => cur.push(c),
                    None => return Err("trailing backslash".into()),
                }
            }
            c if c.is_whitespace() => {
                if in_word {
                    out.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            c => {
                in_word = true;
                cur.push(c);
            }
        }
    }
    if in_word {
        out.push(cur);
    }
    Ok(out)
}

/// Parses what someone typed: `ssh -L 8080:localhost:80 me@host`, or the
/// same without the leading `ssh`.
pub fn parse(line: &str) -> Result<SshCmd, String> {
    let mut words = split(line)?;
    if words.first().map(String::as_str) == Some("ssh") {
        words.remove(0);
    }
    if words.is_empty() {
        return Err("no destination: add user@host".into());
    }
    let mut cmd = SshCmd { args: words.clone(), ..Default::default() };
    // Like OpenSSH: options may come before and after the destination; the
    // first other word after it starts the remote command.
    let mut opts_done = false;
    let mut i = 0;
    while i < words.len() {
        let w = &words[i];
        if !opts_done && cmd.command.is_empty() && w.starts_with('-') && w.len() > 1 {
            if w == "--" {
                opts_done = true;
                i += 1;
                continue;
            }
            // Bundled flags (-tt, -vN), possibly ending in one that takes an
            // argument, glued on (-p2222) or in the next word.
            for (at, opt) in w[1..].char_indices() {
                if FLAGS.contains(opt) {
                    match opt {
                        'N' => cmd.no_shell = true,
                        'f' => return Err("-f would put ssh in the background and leave the tab empty".into()),
                        _ => {}
                    }
                    continue;
                }
                if !WITH_ARG.contains(opt) {
                    return Err(format!("unknown ssh option -{opt}"));
                }
                let glued = &w[1 + at + opt.len_utf8()..];
                let value = if !glued.is_empty() {
                    glued.to_string()
                } else {
                    i += 1;
                    words.get(i).cloned().ok_or_else(|| format!("-{opt} needs a value"))?
                };
                option(&mut cmd, opt, value)?;
                break;
            }
        } else if cmd.destination.is_empty() {
            cmd.destination = w.clone();
        } else {
            cmd.command.push(w.clone());
        }
        i += 1;
    }
    if cmd.destination.is_empty() {
        return Err("no destination: add user@host".into());
    }
    Ok(cmd)
}

fn option(cmd: &mut SshCmd, opt: char, value: String) -> Result<(), String> {
    match opt {
        'L' | 'R' => {
            let parts = split_forward(&value);
            let (bind, port, target) = match parts.as_slice() {
                // -R port (dynamic remote forward) has no target.
                [port] if opt == 'R' => (None, port.clone(), "SOCKS".to_string()),
                [port, host, hport] => (None, port.clone(), format!("{host}:{hport}")),
                [bind, port, host, hport] => (Some(bind.clone()), port.clone(), format!("{host}:{hport}")),
                // Unix socket forwards: -L /path:host:port etc.
                [a, b] => (None, a.clone(), b.clone()),
                _ => return Err(format!("can't read the forward -{opt} {value}: expected [bind:]port:host:hostport")),
            };
            cmd.forwards.push(if opt == 'L' {
                Forward::Local { bind, port, target }
            } else {
                Forward::Remote { bind, port, target }
            });
        }
        'D' => {
            let parts = split_forward(&value);
            let (bind, port) = match parts.as_slice() {
                [port] => (None, port.clone()),
                [bind, port] => (Some(bind.clone()), port.clone()),
                _ => return Err(format!("can't read -D {value}: expected [bind:]port")),
            };
            cmd.forwards.push(Forward::Dynamic { bind, port });
        }
        'J' => cmd.jump = Some(value),
        'p' => cmd.port = Some(value),
        'l' => cmd.user = Some(value),
        'o' => cmd.options.push(value),
        'W' => return Err("-W would connect the tab to a raw socket instead of a shell".into()),
        _ => {}
    }
    Ok(())
}

/// Splits a forward spec on ':' but keeps [IPv6] addresses together.
fn split_forward(spec: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut bracket = false;
    for c in spec.chars() {
        match c {
            '[' => bracket = true,
            ']' => bracket = false,
            ':' if !bracket => {
                out.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    out.push(cur);
    out
}

/// A bind address that makes the port reachable from other machines.
fn is_open_bind(bind: &Option<String>) -> bool {
    matches!(bind.as_deref(), Some("" | "*" | "0.0.0.0" | "[::]" | "::"))
}

impl SshCmd {
    /// The host part, with user and port, for labels.
    pub fn target(&self) -> String {
        let mut t = self.destination.trim_start_matches("ssh://").to_string();
        if let Some(u) = &self.user {
            if !t.contains('@') {
                t = format!("{u}@{t}");
            }
        }
        if let Some(p) = &self.port {
            t = format!("{t}:{p}");
        }
        t
    }

    /// One line for the server list.
    pub fn summary(&self) -> String {
        let mut parts = vec![format!("ssh {}", self.target())];
        if let Some(j) = &self.jump {
            parts.push(format!("via {j}"));
        }
        for f in &self.forwards {
            parts.push(match f {
                Forward::Local { port, target, .. } => format!("L {port}→{target}"),
                Forward::Remote { port, target, .. } => format!("R {port}→{target}"),
                Forward::Dynamic { port, .. } => format!("SOCKS {port}"),
            });
        }
        match self.options.len() {
            0 => {}
            1 => parts.push(format!("-o {}", self.options[0])),
            n => parts.push(format!("{n} options")),
        }
        if self.no_shell {
            parts.push("no shell".into());
        }
        parts.join(" · ")
    }

    /// Sentences explaining what will happen, for the form. Warnings start
    /// with "⚠".
    pub fn explain(&self) -> Vec<String> {
        let host = self.target();
        let mut lines = vec![match &self.jump {
            Some(j) => format!("The node runs ssh to {host}, through {j}."),
            None => format!("The node runs ssh to {host}."),
        }];
        for f in &self.forwards {
            match f {
                Forward::Local { bind, port, target } => {
                    lines.push(format!("Port {port} on the node leads to {target}, as seen from {host}."));
                    if is_open_bind(bind) {
                        lines.push(format!("⚠ Port {port} listens on every interface of the node, not just its localhost."));
                    }
                }
                Forward::Remote { bind, port, target } => {
                    lines.push(format!("Port {port} on {host} leads to {target}, as seen from the node."));
                    if is_open_bind(bind) {
                        lines.push(format!("⚠ Port {port} may listen on every interface of {host} (if its sshd allows it)."));
                    }
                }
                Forward::Dynamic { bind, port } => {
                    lines.push(format!("A SOCKS proxy on node port {port} goes out through {host}."));
                    if is_open_bind(bind) {
                        lines.push(format!("⚠ The proxy on port {port} is open to other machines."));
                    }
                }
            }
        }
        for o in &self.options {
            lines.push(format!("Option {o}."));
        }
        if self.no_shell {
            lines.push("No shell (-N): the tab just keeps the forwards open.".into());
        } else if !self.command.is_empty() {
            lines.push(format!("Runs `{}` there instead of a shell.", self.command.join(" ")));
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_like_a_shell() {
        assert_eq!(split(r#"a 'b c' "d \"e\"" f\ g"#).unwrap(), ["a", "b c", "d \"e\"", "f g"]);
        assert!(split("'oops").is_err());
    }

    #[test]
    fn reads_a_full_command() {
        let c = parse(
            "ssh -o ServerAliveInterval=15 -oConnectTimeout=5 -L 8080:localhost:80 -R 0.0.0.0:9000:localhost:22 \
             -D 1080 -J jump.lan -p2222 -tt me@office2",
        )
        .unwrap();
        assert_eq!(c.destination, "me@office2");
        assert_eq!(c.options, ["ServerAliveInterval=15", "ConnectTimeout=5"]);
        assert_eq!(c.jump.as_deref(), Some("jump.lan"));
        assert_eq!(c.port.as_deref(), Some("2222"));
        assert_eq!(c.forwards.len(), 3);
        assert_eq!(c.args[0], "-o"); // "ssh" itself is dropped
        assert_eq!(c.summary(), "ssh me@office2:2222 · via jump.lan · L 8080→localhost:80 · R 9000→localhost:22 · SOCKS 1080 · 2 options");
        assert!(c.explain().iter().any(|l| l.starts_with("⚠ Port 9000")));
    }

    #[test]
    fn options_after_the_destination_are_the_command() {
        let c = parse("host uptime -p").unwrap();
        assert_eq!(c.destination, "host");
        assert_eq!(c.command, ["uptime", "-p"]);
        assert_eq!(parse("-l root host").unwrap().target(), "root@host");
        let c = parse("host -L 1:a:2 top -d 1").unwrap();
        assert_eq!(c.forwards.len(), 1);
        assert_eq!(c.command, ["top", "-d", "1"]);
    }

    #[test]
    fn catches_mistakes() {
        assert!(parse("").is_err());
        assert!(parse("ssh").is_err());
        assert!(parse("-L 8080 host").is_err());
        assert!(parse("-p").is_err());
        assert!(parse("-f host").is_err());
        assert!(parse("-Z host").is_err());
        assert!(parse("-L 8080:localhost:80").is_err()); // no destination
    }
}
