//! Writing messages and pictures, and reading them back a page at a time.

use super::*;

impl Node {
    pub fn send_message(&self, room: &RoomId, channel: ChannelId, text: &str) -> Result<()> {
        let room = self.0.room(room)?;
        let text = text.trim().to_string();
        ensure!(!text.is_empty(), "message is empty");
        ensure!(
            text.chars().count() <= MAX_TEXT_LEN,
            "message is longer than {MAX_TEXT_LEN} characters"
        );
        ensure!(
            lock(&room.state).is_text_channel(channel),
            "no such text channel"
        );
        self.0.may_post()?;
        self.0
            .append_own(&room, EventBody::Message { channel, text })
    }

    /// Posts a picture, with an optional caption. `width` and `height` only reserve space for
    /// it in the conversation before it has loaded. `thumb` is a small preview of it (an
    /// image itself), or empty.
    pub async fn send_image(
        &self,
        room: &RoomId,
        channel: ChannelId,
        picture: Picture,
    ) -> Result<()> {
        let inner = self.0.clone();
        let room = inner.room(room)?;
        let Picture {
            data,
            width,
            height,
            text,
            thumb,
        } = picture;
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
            lock(&room.state).is_text_channel(channel),
            "no such text channel"
        );
        // Hashing, looking inside and writing megabytes: not on an async thread.
        tokio::task::spawn_blocking(move || {
            ensure!(
                image_mime(&data).is_some(),
                "only PNG, JPEG, GIF and WebP images can be sent"
            );
            ensure!(
                image_fits(&data, u32::MAX, MAX_IMAGE_PIXELS),
                "that image has too many pixels to send"
            );
            // A preview is shown without being asked for, so it is held to the same.
            let thumb = match thumb_url(&thumb) {
                Some(_) if image_fits(&thumb, MAX_THUMB_EDGE, MAX_IMAGE_PIXELS) => thumb,
                _ => Vec::new(),
            };
            inner.may_post()?;
            let hash = *blake3::hash(&data).as_bytes();
            let existed = inner.blob_path(&hash).exists();
            inner.write_blob(&hash, &data)?;
            let (size, width, height) = (
                data.len() as u32,
                width.clamp(1, crate::state::MAX_IMAGE_EDGE),
                height.clamp(1, crate::state::MAX_IMAGE_EDGE),
            );
            // The form with a preview is newer: version 0.2 cannot read it.
            let body = match thumb.is_empty() {
                false => EventBody::ImageV2 {
                    channel,
                    hash,
                    size,
                    width,
                    height,
                    text,
                    thumb,
                },
                true => EventBody::Image {
                    channel,
                    hash,
                    size,
                    width,
                    height,
                    text,
                },
            };
            if let Err(err) = inner.append_own(&room, body) {
                // Nothing refers to the file we just wrote, unless it was here before.
                let unused = !existed
                    && lock(&inner.store)
                        .present_blobs()
                        .is_ok_and(|all| !all.contains(&hash));
                if unused {
                    let _ = std::fs::remove_file(inner.blob_path(&hash));
                }
                return Err(err);
            }
            inner.trim_cache();
            Ok(())
        })
        .await?
    }

    /// Whether this device may write in the room at this moment: it is a member, and has
    /// caught up with what others hold of its own log.
    pub fn can_post(&self, room: &RoomId) -> bool {
        let Ok(room) = self.0.room(room) else {
            return false;
        };
        let _writing = lock(&room.append);
        self.0.own_seq(&room).is_ok()
    }

    /// A page of messages ending just before `before` (a message's `ts` and `id`), or the
    /// newest page.
    pub fn messages(
        &self,
        room: &RoomId,
        channel: ChannelId,
        before: Option<(u64, String)>,
        limit: usize,
    ) -> Result<Vec<MessageView>> {
        lock(&self.0.store).messages(room, channel, before, limit.clamp(1, 500))
    }
}

/// A picture to post.
pub struct Picture {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// The caption, or empty.
    pub text: String,
    /// A small preview, itself an image, or empty.
    pub thumb: Vec<u8>,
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
