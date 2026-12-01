use crate::ids::SocketDescriptor;
use crate::ProtocolError;
use std::io;
use std::path::{Path, PathBuf};

pub const SOCKET_DIR_ENV: &str = "RUSTAB_SOCKET_DIR";

pub fn socket_dir() -> PathBuf {
    let env_override = std::env::var(SOCKET_DIR_ENV).ok();
    socket_dir_from_env(env_override.as_deref())
}

pub fn socket_dir_from_env(env_override: Option<&str>) -> PathBuf {
    if let Some(raw) = env_override {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }

    #[cfg(unix)]
    {
        let uid = crate::process::effective_uid();
        PathBuf::from(format!("/tmp/rustab-{uid}"))
    }

    #[cfg(not(unix))]
    {
        let username = std::env::var("USER").unwrap_or_else(|_| "unknown".into());
        PathBuf::from(format!("/tmp/rustab-{username}"))
    }
}

pub fn prepare_socket_dir() -> Result<PathBuf, ProtocolError> {
    let dir = socket_dir();
    prepare_socket_dir_at(&dir)?;
    Ok(dir)
}

pub fn prepare_socket_dir_at(dir: &Path) -> Result<(), ProtocolError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

        match std::fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(ProtocolError::Io(error)),
        }

        let metadata = trusted_socket_dir_metadata(dir)?;
        let mode = metadata.permissions().mode() & 0o777;
        if mode != 0o700 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        validate_socket_dir(dir)?;
    }

    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)?;
        validate_socket_dir(dir)?;
    }

    Ok(())
}

pub fn validate_socket_dir(dir: &Path) -> Result<(), ProtocolError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let metadata = trusted_socket_dir_metadata(dir)?;
        let mode = metadata.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(ProtocolError::UnsafeSocketDir {
                path: dir.to_path_buf(),
                reason: format!("permissions are {mode:o}, expected 700"),
            });
        }
    }

    #[cfg(not(unix))]
    {
        let metadata = std::fs::metadata(dir)?;
        if !metadata.is_dir() {
            return Err(ProtocolError::UnsafeSocketDir {
                path: dir.to_path_buf(),
                reason: "path is not a directory".to_string(),
            });
        }
    }

    Ok(())
}

pub fn socket_path(dir: &Path, descriptor: SocketDescriptor) -> PathBuf {
    dir.join(descriptor.filename())
}

#[cfg(unix)]
fn trusted_socket_dir_metadata(dir: &Path) -> Result<std::fs::Metadata, ProtocolError> {
    use std::os::unix::fs::MetadataExt;

    let metadata = std::fs::symlink_metadata(dir)?;
    if !metadata.file_type().is_dir() {
        return Err(ProtocolError::UnsafeSocketDir {
            path: dir.to_path_buf(),
            reason: "path is not a directory".to_string(),
        });
    }

    let uid = crate::process::effective_uid();
    if metadata.uid() != uid {
        return Err(ProtocolError::UnsafeSocketDir {
            path: dir.to_path_buf(),
            reason: format!("owned by uid {}, expected uid {}", metadata.uid(), uid),
        });
    }

    Ok(metadata)
}
