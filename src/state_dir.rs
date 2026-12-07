//! Zavora's per-directory state folder, `.zavora/`.
//!
//! A run keeps its memory database, telemetry, todos, file history and logs in
//! `.zavora/` in the working directory. When Zavora creates that folder it also
//! writes a `.gitignore` of `*` inside it, so `git add -A` leaves the state out
//! of commits. A `.zavora/` that already exists, and the project's own
//! `.gitignore`, are never changed.

use std::io::Write;
use std::path::{Path, PathBuf};

/// The `.gitignore` written into a `.zavora/` folder Zavora creates.
pub const GITIGNORE: &str = "# Written by Zavora when it created this folder, so its databases, logs and\n\
# history stay out of commits. To commit project configuration kept here, such as\n\
# config.toml, add it with `git add -f`, or delete this file.\n\
*\n";

/// Creates `base/.zavora` and returns its path; when this call creates the
/// folder, also writes [`GITIGNORE`] into it as `.gitignore`.
///
/// An existing `.zavora` (a folder or a link) is left as it is. A failure to
/// write the `.gitignore` leaves the folder without one, as before 2.2, and is
/// logged rather than failing the run.
///
/// # Errors
///
/// Returns the I/O error when the folder cannot be created.
///
/// # Example
///
/// ```rust
/// let base = tempfile::tempdir().unwrap();
/// let dir = zavora_cli::state_dir::create(base.path()).unwrap();
/// assert_eq!(
///     std::fs::read_to_string(dir.join(".gitignore")).unwrap(),
///     zavora_cli::state_dir::GITIGNORE
/// );
/// ```
pub fn create(base: &Path) -> std::io::Result<PathBuf> {
    let dir = base.join(".zavora");
    let made = match std::fs::create_dir(&dir) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(base)?;
            std::fs::create_dir(&dir)
        }
        made => made,
    };
    match made {
        Ok(()) => {
            // `create_new` also refuses a link planted at the name.
            let written = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(dir.join(".gitignore"))
                .and_then(|mut file| file.write_all(GITIGNORE.as_bytes()));
            if let Err(error) = written {
                tracing::warn!(
                    path = %dir.display(),
                    error = %error,
                    "could not write .gitignore in the new .zavora folder"
                );
            }
            Ok(dir)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(dir),
        Err(error) => Err(error),
    }
}
