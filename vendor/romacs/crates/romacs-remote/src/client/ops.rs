//! Mutating filesystem, symlink, permission, watch, and deployment helpers on
//! [`RemoteManager`], each automatically invalidating affected cache entries.
use std::path::Path;

use romacs_remote_proto::msg::{ErrorCode, Request, Response, RpcError};
use romacs_remote_proto::path::RemotePath;

use super::RemoteManager;

impl RemoteManager {
    pub fn read_link(&self, remote: &RemotePath) -> Result<Option<String>, RpcError> {
        let conn = self.get_or_connect(remote)?;
        match conn.call(Request::ReadLink { path: remote.localname.clone() })? {
            Response::OptText(v) => Ok(v),
            other => Err(RpcError::new(ErrorCode::Io, format!("unexpected read_link reply: {other:?}"))),
        }
    }

    pub fn mkdir(&self, remote: &RemotePath, parents: bool, mode: Option<u32>) -> Result<(), RpcError> {
        let conn = self.get_or_connect(remote)?;
        let _ = conn.call(Request::Mkdir { path: remote.localname.clone(), parents, mode })?;
        self.invalidate(remote);
        Ok(())
    }

    pub fn remove(&self, remote: &RemotePath, recursive: bool, is_dir: bool) -> Result<(), RpcError> {
        let conn = self.get_or_connect(remote)?;
        let _ = conn.call(Request::Remove { path: remote.localname.clone(), recursive, is_dir })?;
        self.invalidate(remote);
        Ok(())
    }

    pub fn rename(&self, from: &RemotePath, to: &RemotePath, replace: bool) -> Result<(), RpcError> {
        let conn = self.get_or_connect(from)?;
        let _ = conn.call(Request::Rename {
            from: from.localname.clone(),
            to: to.localname.clone(),
            replace,
        })?;
        self.invalidate(from);
        self.invalidate(to);
        Ok(())
    }

    pub fn copy(
        &self,
        from: &RemotePath,
        to: &RemotePath,
        replace: bool,
        preserve_time: bool,
    ) -> Result<(), RpcError> {
        let conn = self.get_or_connect(from)?;
        let _ = conn.call(Request::Copy {
            from: from.localname.clone(),
            to: to.localname.clone(),
            replace,
            preserve_time,
        })?;
        self.invalidate(to);
        Ok(())
    }

    pub fn symlink(&self, target: &str, link: &RemotePath, replace: bool) -> Result<(), RpcError> {
        let conn = self.get_or_connect(link)?;
        let _ = conn.call(Request::Symlink {
            target: target.to_owned(),
            link_path: link.localname.clone(),
            replace,
        })?;
        self.invalidate(link);
        Ok(())
    }

    pub fn hard_link(&self, target: &str, link: &RemotePath, replace: bool) -> Result<(), RpcError> {
        let conn = self.get_or_connect(link)?;
        let _ = conn.call(Request::HardLink {
            target: target.to_owned(),
            link_path: link.localname.clone(),
            replace,
        })?;
        self.invalidate(link);
        Ok(())
    }

    pub fn set_modes(&self, remote: &RemotePath, mode: u32) -> Result<(), RpcError> {
        let conn = self.get_or_connect(remote)?;
        let _ = conn.call(Request::SetModes { path: remote.localname.clone(), mode })?;
        self.invalidate(remote);
        Ok(())
    }

    pub fn set_times(
        &self,
        remote: &RemotePath,
        atime_sec: i64,
        atime_nsec: u32,
        mtime_sec: i64,
        mtime_nsec: u32,
    ) -> Result<(), RpcError> {
        let conn = self.get_or_connect(remote)?;
        let _ = conn.call(Request::SetTimes {
            path: remote.localname.clone(),
            atime_sec,
            atime_nsec,
            mtime_sec,
            mtime_nsec,
        })?;
        self.invalidate(remote);
        Ok(())
    }

    pub fn resolve_exec_path(&self, remote: &RemotePath, extra: Vec<String>) -> Result<Vec<String>, RpcError> {
        let conn = self.get_or_connect(remote)?;
        match conn.call(Request::ResolveExecPath { extra_paths: extra })? {
            Response::TextList(dirs) => Ok(dirs),
            other => Err(RpcError::new(ErrorCode::Io, format!("unexpected exec_path reply: {other:?}"))),
        }
    }

    pub fn watch_add(&self, remote: &RemotePath, watch_attributes: bool) -> Result<(String, u64), RpcError> {
        let conn = self.get_or_connect(remote)?;
        match conn.call(Request::WatchAdd { path: remote.localname.clone(), watch_attributes })? {
            Response::WatchId(id) => Ok((conn.key.clone(), id)),
            other => Err(RpcError::new(ErrorCode::Io, format!("unexpected watch_add reply: {other:?}"))),
        }
    }

    pub fn watch_remove(&self, conn_key: &str, watch_id: u64) -> Result<(), RpcError> {
        let conn = self
            .conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(conn_key)
            .cloned();
        if let Some(conn) = conn {
            let _ = conn.call(Request::WatchRemove { watch_id });
        }
        Ok(())
    }

    pub fn ping_us(&self, remote: &RemotePath) -> Result<u64, RpcError> {
        let conn = self.get_or_connect(remote)?;
        conn.ping_us()
    }

    /// Deploy a local `romacs-remote` binary to `~/.cache/romacs/bin/romacs-remote`
    /// on the remote host (atomic write + `0o755`), then reconnect natively.
    pub fn deploy_native_binary(&self, remote: &RemotePath, local_bin: &Path) -> Result<String, RpcError> {
        let bytes = std::fs::read(local_bin).map_err(|e| RpcError::from_io(&e))?;
        let conn = self.get_or_connect(remote)?;
        let bin_dir = format!("{}/.cache/romacs/bin", conn.hello.home.trim_end_matches('/'));
        let bin_path = format!("{bin_dir}/romacs-remote");
        let dir_remote = remote.with_localname(bin_dir);
        let file_remote = remote.with_localname(bin_path.clone());
        self.mkdir(&dir_remote, true, Some(0o755))?;
        self.write_file(&file_remote, bytes, None, false, true, Some(0o755))?;
        let key = remote.connection_key();
        self.disconnect(&key);
        let reconnected = self.get_or_connect(remote)?;
        Ok(format!("{} ({})", reconnected.hello.backend, bin_path))
    }
}
