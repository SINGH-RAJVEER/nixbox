//! Linux renderer selection for the main window and sudo's password prompt.

use std::ffi::OsStr;
use std::os::unix::process::CommandExt as _;
use std::process::Command;

use anyhow::{Context as _, Result, bail};

const LAVAPIPE_ICD: Option<&str> = option_env!("NIXBOX_LAVAPIPE_ICD");

/// Replace the process image so Vulkan and GPUI initialize from scratch.
/// The native executable keeps the wrapper's environment and all original arguments.
pub(crate) fn use_software() -> Result<()> {
	let Some(icd) = LAVAPIPE_ICD else {
		bail!("software rendering needs a NixBox package with bundled Lavapipe");
	};
	if software_active(icd) {
		return Ok(());
	}

	let exe = std::env::current_exe().context("locating the nixbox executable")?;
	let error = Command::new(exe)
		.args(std::env::args_os().skip(1))
		.env("VK_DRIVER_FILES", icd)
		.env_remove("VK_ICD_FILENAMES")
		.env_remove("VK_ADD_DRIVER_FILES")
		.env_remove("VK_LOADER_DRIVERS_SELECT")
		.env_remove("VK_LOADER_DRIVERS_DISABLE")
		// GPUI also enables OpenGL. Disable GLVND's EGL vendors and request
		// software rendering if a non-GLVND Mesa EGL is on the library path.
		.env("__EGL_VENDOR_LIBRARY_FILENAMES", "")
		.env("LIBGL_ALWAYS_SOFTWARE", "1")
		.exec();
	Err(error).context("restarting with bundled Lavapipe")
}

pub(crate) fn retry_window(error: &anyhow::Error) {
	if LAVAPIPE_ICD.is_some_and(|icd| !software_active(icd)) && renderer_error(error) {
		eprintln!("nixbox-gui: {error:#}. Retrying with bundled Lavapipe.");
		if let Err(error) = use_software() {
			eprintln!("nixbox-gui: {error:#}");
		}
	}
}

fn software_active(icd: &str) -> bool {
	std::env::var_os("VK_DRIVER_FILES").as_deref() == Some(OsStr::new(icd))
		&& std::env::var_os("__EGL_VENDOR_LIBRARY_FILENAMES").as_deref() == Some(OsStr::new(""))
		&& std::env::var_os("LIBGL_ALWAYS_SOFTWARE").as_deref() == Some(OsStr::new("1"))
		&& std::env::var_os("VK_LOADER_DRIVERS_SELECT").is_none()
		&& std::env::var_os("VK_LOADER_DRIVERS_DISABLE").is_none()
}

// GPUI returns untyped errors for these initial renderer failures. Match only
// those diagnostics so display connection, configuration and app errors do not retry.
fn renderer_error(error: &anyhow::Error) -> bool {
	error.chain().any(|cause| {
		let message = cause.to_string();
		matches!(
			message.as_str(),
			"No GPU adapters found" | "No GPU adapter found that can configure the display surface"
		) || message.starts_with("Failed to create surface: ")
	})
}
