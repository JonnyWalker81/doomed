use super::*;

impl Leaf<'_> {
    pub fn filesave_mkdir(&mut self, path: &std::path::Path) -> std::io::Result<()> {
        crate::host::create_dir(path, 0o777)
    }
    pub fn filesave_unlink(&mut self, path: &std::path::Path) -> std::io::Result<()> {
        crate::host::remove_file(path)
    }
    pub fn filesave_access(&self, path: &std::ffi::OsStr, mode: i32) -> std::io::Result<()> {
        crate::host::access(&c_path(path)?, mode, crate::host::Ids::Effective)
    }
    pub fn filesave_chmod(&mut self, path: &std::path::Path, mode: u32, nofollow: bool) -> std::io::Result<()> {
        let path = c_path(path.as_os_str())?;
        crate::host::chmod(&path, mode, nofollow)
    }
    /// umask: replace the process's file mode creation mask.
    pub fn filesave_set_umask(&mut self, mask: u32) {
        crate::host::set_umask(mask);
    }
    pub fn filesave_rename(&mut self, from: &std::path::Path, to: &std::path::Path, replace: bool) -> std::io::Result<()> {
        if replace { return crate::host::rename(from, to) }
        let (from, to) = (c_path(from.as_os_str())?, c_path(to.as_os_str())?);
        crate::host::rename_noreplace(&from, &to)
    }
    /// utimensat: both times set to TIME (seconds, nanoseconds), or now.
    pub fn filesave_utimens(&mut self, path: &std::path::Path, time: Option<(i64, i64)>, nofollow: bool) -> std::io::Result<()> {
        let path = c_path(path.as_os_str())?;
        crate::host::set_times(&path, time, nofollow)
    }
}

fn c_path(path: &std::ffi::OsStr) -> std::io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(path.as_bytes()).map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))
}
