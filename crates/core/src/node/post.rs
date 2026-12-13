//! Writing messages and pictures, and reading them back a page at a time.

use super::*;

impl Node {
    pub fn send_message(&self, room: &str, channel: ChannelId, text: &str) -> Result<()> {
        let room = self.0.room(room)?;
        let text = text.trim().to_string();
        ensure!(!text.is_empty(), "message is empty");
        ensure!(
            text.chars().count() <= MAX_TEXT_LEN,
            "message is longer than {MAX_TEXT_LEN} characters"
        );
        ensure!(
            lock(&room.state)
                .channels
                .iter()
                .any(|c| c.id == channel && c.kind == ChannelKind::Text),
            "no such text channel"
        );
        self.0.may_post()?;
        self.0
            .append_own(&room, EventBody::Message { channel, text })
    }

    /// Posts a picture, with an optional caption. `width` and `height` only reserve space for
    /// it in the conversation before it has loaded. `thumb` is a small preview of it (an
    /// image itself), or empty.
    #[allow(clippy::too_many_arguments)]
    pub fn send_image(
        &self,
        room: &str,
        channel: ChannelId,
        data: &[u8],
        width: u32,
        height: u32,
        text: &str,
        thumb: &[u8],
    ) -> Result<()> {
        let inner = &self.0;
        let room = inner.room(room)?;
        let text = text.trim().to_string();
        ensure!(
            text.chars().count() <= MAX_TEXT_LEN,
            "caption is longer than {MAX_TEXT_LEN} characters"
        );
        ensure!(
            !data.is_empty() && data.len() <= MAX_IMAGE_BYTES,
            "images can be up to {} MB",
            MAX_IMAGE_BYTES / (1024 * 1024)
        );
        ensure!(
            image_mime(data).is_some(),
            "only PNG, JPEG, GIF and WebP images can be sent"
        );
        ensure!(
            lock(&room.state)
                .channels
                .iter()
                .any(|c| c.id == channel && c.kind == ChannelKind::Text),
            "no such text channel"
        );
        ensure!(
            image_fits(data, u32::MAX, MAX_IMAGE_PIXELS),
            "that image has too many pixels to send"
        );
        inner.may_post()?;
        let hash = *blake3::hash(data).as_bytes();
        inner.write_blob(&hash, data)?;
        let (size, width, height) = (
            data.len() as u32,
            width.clamp(1, 16384),
            height.clamp(1, 16384),
        );
        // The form with a preview is newer: version 0.2 cannot read it.
        let body = match thumb_url(thumb) {
            Some(_) => EventBody::ImageV2 {
                channel,
                hash,
                size,
                width,
                height,
                text,
                thumb: thumb.to_vec(),
            },
            None => EventBody::Image {
                channel,
                hash,
                size,
                width,
                height,
                text,
            },
        };
        inner.append_own(&room, body)?;
        inner.trim_cache();
        Ok(())
    }

    /// A page of messages ending just before `before` (a message's `ts` and `id`), or the
    /// newest page.
    pub fn messages(
        &self,
        room: &str,
        channel: ChannelId,
        before: Option<(u64, String)>,
        limit: usize,
    ) -> Result<Vec<MessageView>> {
        let id: RoomId = room.parse().map_err(|_| anyhow!("bad room id"))?;
        lock(&self.0.store).messages(&id, channel, before, limit.clamp(1, 500))
    }
}

impl Inner {
    /// Keeps this device to a pace a person could type at, so that a stuck key or a script
    /// cannot bury a room.
    pub(super) fn may_post(&self) -> Result<()> {
        ensure!(
            lock(&self.send_limit).try_take(1.0),
            "you are sending messages too quickly. Wait a moment"
        );
        Ok(())
    }
}
