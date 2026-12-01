use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn new(prefix: &str) -> Self {
        let pid = std::process::id();
        let base = std::env::temp_dir();
        for seq in 0u64..4096 {
            let candidate = base.join(format!("rustab-sim-{prefix}-{pid}-{seq}"));
            match std::fs::create_dir(&candidate) {
                Ok(()) => return Self { path: candidate },
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!(
                    "failed to create temp directory {}: {error}",
                    candidate.display()
                ),
            }
        }
        panic!("could not allocate unique temp directory for prefix {prefix}");
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}
