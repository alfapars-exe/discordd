//! The DM reader of services/report_service.go: a report whose source kind
//! is "dm" reads its message as the reporter would,
//! `dms.GetMessagesAround(reporter, channel, message, 1)`.

use super::Dms;
use super::repo;

impl Dms {
    /// The author of `message` when the one-message page around it in
    /// `channel` is that message and `reporter` may read it. None stands
    /// for everything the report service answers "message is unavailable":
    /// an unknown channel, a reporter who is not one of its two users, a
    /// message that is not in it, or a failed read.
    pub async fn report_source_author(
        &self,
        reporter: &str,
        channel: &str,
        message: &str,
    ) -> Option<String> {
        let mut c = self.conn().await.ok()?;
        Self::membership(&mut c, reporter, channel).await.ok()?;
        if !repo::anchor_exists(&mut c, channel, message).await.ok()? {
            return None;
        }
        // limit 1: half is 0, so the older side keeps nothing and the
        // newer side keeps the anchor alone.
        let (_, mut page) = repo::history_around(&mut c, channel, message, 0)
            .await
            .ok()?;
        page.truncate(1);
        Self::enrich(&mut c, &mut page).await.ok()?;
        match page.as_slice() {
            [m] if m.id == message => Some(m.user_id.clone()),
            _ => None,
        }
    }
}
