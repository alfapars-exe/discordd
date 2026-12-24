//! The group reader of services/report_service.go: a report whose source
//! kind is "group" needs the reporter in the group (`IsMember`) and the
//! message in it (`GetMessage`).

use super::Groups;
use super::repo;

impl Groups {
    /// The author of `message` in `group` when `reporter` is a member.
    /// None stands for everything the report service answers "message is
    /// unavailable": not a member (a removed member included), a message
    /// that is not in the group, or a failed read.
    pub async fn report_source_author(
        &self,
        reporter: &str,
        group: &str,
        message: &str,
    ) -> Option<String> {
        let mut c = self.pool.acquire().await.ok()?;
        if !repo::is_member(&mut c, group, reporter).await.ok()? {
            return None;
        }
        let m = repo::message(&mut c, group, message).await.ok()?;
        (m.id == message).then_some(m.user_id)
    }
}
