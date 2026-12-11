//! The user and group databases from a leaf (`crate::user_db`).
use super::Leaf;
use crate::user_db::{self, Account};

impl Leaf<'_> {
    /// UID's account (`user_db::by_uid`).
    pub(crate) fn account_by_uid(&mut self, uid: u32) -> Option<Account> {
        user_db::by_uid(uid)
    }

    /// The account of login NAME (`user_db::by_name`).
    pub(crate) fn account_by_name(&mut self, name: &str) -> Option<Account> {
        user_db::by_name(name)
    }

    /// UID's password entry, read with a BUFFER of that many bytes.
    pub(crate) fn user_entry(&mut self, uid: u32, buffer: usize) -> std::result::Result<crate::host::Passwd, i32> {
        crate::host::user_by_uid(uid, buffer)
    }

    /// GID's group name, read with a BUFFER of that many bytes.
    pub(crate) fn group_name_of(&mut self, gid: u32, buffer: usize) -> std::result::Result<Vec<u8>, i32> {
        crate::host::group_by_gid(gid, buffer)
    }

    /// The database's user names, or with GROUPS its group names.
    pub(crate) fn account_names_of(&mut self, groups: bool) -> Vec<Vec<u8>> {
        crate::host::account_names(groups)
    }
}
