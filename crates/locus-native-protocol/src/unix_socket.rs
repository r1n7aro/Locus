//! The desktop and the editor may inherit different TMPDIRs. Use the system
//! sticky directory and an owner-only subdirectory for the command channel.
//! The marker contains a logical pipe name, never a filesystem path.
use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::PathBuf;

pub fn path(pipe_name: &str) -> io::Result<PathBuf> {
    // SAFETY: geteuid has no arguments or preconditions.
    let uid = unsafe { libc::geteuid() };
    let dir = PathBuf::from(format!("/tmp/locus-{uid}"));
    match fs::DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let meta = fs::symlink_metadata(&dir)?;
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("Unsafe Locus socket directory {}", dir.display()),
        ));
    }
    // Hash even a caller-supplied name so it cannot escape this directory
    // and fits Darwin's 104-byte sockaddr_un.sun_path with a test namespace.
    let digest = crate::names::digest_key(pipe_name);
    Ok(dir.join(format!("{digest}.sock")))
}
