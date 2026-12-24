//! Signing in to GitHub through the `gh` CLI, which the flake browser uses
//! for every API request.

use std::process::{Command as StdCommand, Stdio};

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

/// Where the one-time code from [`login`] is entered.
pub const DEVICE_URL: &str = "https://github.com/login/device";

/// What to tell someone who has no `gh` to sign in with.
pub const INSTALL_HINT: &str =
	"Install `gh` from NixBox's package search, apply the change, then come back.";

/// Why GitHub cannot be reached on the user's behalf.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AccessError {
	#[error("the GitHub CLI (`gh`) is not installed")]
	Missing,
	#[error("not signed in to GitHub")]
	SignedOut,
}

/// Whether a front-end can search GitHub, and how far a sign-in has come.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Gate {
	#[default]
	Open,
	Missing,
	SignedOut {
		/// Why the last sign-in attempt failed.
		error: Option<String>,
	},
	SigningIn {
		/// The one-time code, once `gh` has printed it.
		code: Option<String>,
	},
}

impl From<AccessError> for Gate {
	fn from(error: AccessError) -> Self {
		match error {
			AccessError::Missing => Self::Missing,
			AccessError::SignedOut => Self::SignedOut { error: None },
		}
	}
}

/// The access problem behind `error`, if that is what it was.
#[must_use]
pub fn access_error(error: &anyhow::Error) -> Option<AccessError> {
	error.downcast_ref::<AccessError>().copied()
}

/// The error for a `gh` that could not be started.
pub(crate) fn spawn_error(error: std::io::Error) -> anyhow::Error {
	if error.kind() == std::io::ErrorKind::NotFound {
		AccessError::Missing.into()
	} else {
		anyhow::Error::new(error).context("invoking `gh`")
	}
}

/// Whether a failed `gh api` call failed for want of credentials: `gh` exits
/// with 4 when it has none, and GitHub answers 401 to one that expired or was
/// revoked. Offline and rate-limit failures are neither.
pub(crate) fn rejected(code: Option<i32>, stderr: &str) -> bool {
	code == Some(4) || stderr.contains("HTTP 401")
}

/// Checks for a stored or environment token without touching the network, so
/// an expired token only shows once a request is refused.
pub async fn access() -> Option<AccessError> {
	let status = Command::new("gh")
		.args(["auth", "token", "--hostname", "github.com"])
		.stdin(Stdio::null())
		.stdout(Stdio::null())
		.stderr(Stdio::null())
		.kill_on_drop(true)
		.status()
		.await;
	match status {
		Ok(status) if status.success() => None,
		Ok(_) => Some(AccessError::SignedOut),
		Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(AccessError::Missing),
		Err(_) => None,
	}
}

/// Runs the browser device flow and returns once the user has authorized it.
/// Without a terminal `gh` prints the code and waits, but opens nothing, so
/// the caller shows the code and opens [`DEVICE_URL`]. Dropping the future
/// kills `gh`.
pub async fn login(mut on_code: impl FnMut(String) + Send) -> Result<()> {
	let mut child = Command::new("gh")
		.args(["auth", "login", "--web", "--hostname", "github.com"])
		.stdin(Stdio::null())
		.stdout(Stdio::null())
		.stderr(Stdio::piped())
		.kill_on_drop(true)
		.spawn()
		.map_err(spawn_error)?;
	let stderr = child.stderr.take().context("reading `gh` output")?;
	let mut lines = BufReader::new(stderr).lines();
	// `gh` can explain a refusal over several lines, as for a set `GH_TOKEN`.
	let mut tail = Vec::new();
	let mut shown = false;
	while let Some(line) = lines.next_line().await? {
		if !shown && let Some(code) = one_time_code(&line) {
			shown = true;
			on_code(code.to_string());
		}
		if !line.trim().is_empty() {
			tail.push(line.trim().to_string());
			if tail.len() > 3 {
				tail.remove(0);
			}
		}
	}
	if !child.wait().await?.success() {
		bail!("{}", tail.join(" "));
	}
	Ok(())
}

/// The `XXXX-XXXX` code in a line of `gh` output. The wording around it
/// depends on whether `gh` also copied it to the clipboard.
fn one_time_code(line: &str) -> Option<&str> {
	line.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
		.find(|word| {
			word.len() == 9
				&& word.bytes().enumerate().all(|(index, byte)| {
					if index == 4 {
						byte == b'-'
					} else {
						byte.is_ascii_uppercase() || byte.is_ascii_digit()
					}
				})
		})
}

/// Opens `url` with the desktop's handler. Best effort: the caller keeps the
/// address on screen for sessions with no browser.
pub fn open_url(url: &str) {
	let child = StdCommand::new("xdg-open")
		.arg(url)
		.stdin(Stdio::null())
		.stdout(Stdio::null())
		.stderr(Stdio::null())
		.spawn();
	if let Ok(mut child) = child {
		std::thread::spawn(move || child.wait());
	}
}

#[cfg(test)]
mod tests {
	use super::{one_time_code, rejected};

	#[test]
	fn reads_the_code_from_either_wording() {
		assert_eq!(
			one_time_code("! First copy your one-time code: AB12-CD34"),
			Some("AB12-CD34")
		);
		assert_eq!(
			one_time_code("! One-time code (AB12-CD34) copied to clipboard"),
			Some("AB12-CD34")
		);
		assert_eq!(one_time_code("No clipboard utilities available."), None);
		assert_eq!(
			one_time_code("Open this URL: https://github.com/login/device"),
			None
		);
	}

	#[test]
	fn only_credential_failures_ask_for_a_sign_in() {
		assert!(rejected(Some(4), ""));
		assert!(rejected(Some(1), "gh: Bad credentials (HTTP 401)"));
		assert!(!rejected(Some(1), "gh: API rate limit exceeded (HTTP 403)"));
		assert!(!rejected(Some(1), "error connecting to api.github.com"));
	}
}
