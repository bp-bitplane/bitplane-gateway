//! User-run hosts (gateway ADR 0039): one system `ssh` per host connection,
//! running a `bitplane-sessiond stdio --no-start` the user installed there.

use std::process::Stdio;

use tokio::process::{Child, Command};

pub const DEFAULT_COMMAND: &str = "bitplane-sessiond stdio --no-start";

/// ssh exits 255 on its own failures; any other code is the remote command's.
pub const SSH_FAILED_EXIT: i32 = 255;

const BATCH_MODE: &str = "BatchMode=yes";

/// Dropped when `ssh_args` sets the same option, since ssh keeps the first.
const KEEPALIVE: [(&str, &str); 2] = [("ServerAliveInterval", "15"), ("ServerAliveCountMax", "3")];

#[derive(Debug, Clone, PartialEq)]
pub struct SshHost {
    pub destination: String,
    pub ssh_args: Vec<String>,
    pub command: Option<String>,
}

impl SshHost {
    /// `ssh`'s arguments: the defaults, `ssh_args`, the destination and the
    /// command, which the remote shell runs.
    pub fn args(&self) -> Vec<String> {
        let mut args = vec!["-o".to_string(), BATCH_MODE.to_string()];
        for (key, value) in KEEPALIVE {
            if !sets_option(&self.ssh_args, key) {
                args.extend(["-o".to_string(), format!("{key}={value}")]);
            }
        }
        args.extend(self.ssh_args.iter().cloned());
        args.push(self.destination.clone());
        args.push(
            self.command
                .clone()
                .unwrap_or_else(|| DEFAULT_COMMAND.to_string()),
        );
        args
    }

    /// Killed when dropped.
    pub fn spawn(&self) -> std::io::Result<Child> {
        Command::new("ssh")
            .args(self.args())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
    }
}

/// Whether `args` holds `-o <key>=…` or `-o<key> …`, ignoring case as ssh does.
fn sets_option(args: &[String], key: &str) -> bool {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let option = match arg.strip_prefix("-o") {
            Some("") => args.next().map(String::as_str),
            Some(inline) => Some(inline),
            None => None,
        };
        if let Some(option) = option {
            let name = option.split(['=', ' ', '\t']).next().unwrap_or_default();
            if name.eq_ignore_ascii_case(key) {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(ssh_args: &[&str], command: Option<&str>) -> SshHost {
        SshHost {
            destination: "me@box".into(),
            ssh_args: ssh_args.iter().map(|arg| arg.to_string()).collect(),
            command: command.map(Into::into),
        }
    }

    #[test]
    fn the_defaults_come_first_and_the_command_last() {
        assert_eq!(
            host(&["-p", "2222"], None).args(),
            [
                "-o",
                "BatchMode=yes",
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=3",
                "-p",
                "2222",
                "me@box",
                "bitplane-sessiond stdio --no-start",
            ]
        );
    }

    #[test]
    fn ssh_args_override_the_keepalive_defaults_in_any_spelling() {
        for ssh_args in [
            &["-o", "ServerAliveInterval=60"][..],
            &["-oServerAliveInterval=60"],
            &["-o", "serveraliveinterval 60"],
        ] {
            let args = host(ssh_args, Some("sessiond stdio")).args();
            assert!(
                !args.contains(&"ServerAliveInterval=15".to_string()),
                "{args:?}"
            );
            assert!(
                args.contains(&"ServerAliveCountMax=3".to_string()),
                "{args:?}"
            );
            assert_eq!(args.last().unwrap(), "sessiond stdio");
        }
    }

    #[test]
    fn batch_mode_is_always_set() {
        let args = host(&["-o", "BatchMode=no"], None).args();
        assert_eq!(args[..2], ["-o", "BatchMode=yes"]);
    }
}
