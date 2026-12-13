//! Pictures: the files, fetching what the log mentions, serving them to members.

use super::*;

impl Node {
    /// An image's type and bytes, once it has arrived.
    pub async fn image(&self, room: &str, hash: &str) -> Result<(&'static str, Vec<u8>)> {
        let id: RoomId = room.parse().map_err(|_| anyhow!("bad room id"))?;
        let hash: BlobHash = from_hex(hash).context("bad image id")?;
        let have = lock(&self.0.store)
            .blob_ref(&id, &hash)?
            .is_some_and(|(_, have)| have);
        ensure!(have, "this image has not arrived yet");
        let data = tokio::fs::read(self.0.blob_path(&hash)).await?;
        let mime = image_mime(&data).context("not an image")?;
        // A small file can still unpack into more memory than there is.
        ensure!(
            image_fits(&data, u32::MAX, MAX_IMAGE_PIXELS),
            "this image has too many pixels to show safely"
        );
        Ok((mime, data))
    }

    /// Fetches an image that was held back for being too big, too old or one of too many.
    pub fn fetch_image(&self, room: &str, hash: &str) -> Result<()> {
        let room = self.0.room(room)?;
        let hash: BlobHash = from_hex(hash).context("bad image id")?;
        ensure!(
            lock(&self.0.store).want_blob(&room.id, &hash)?,
            "no such image"
        );
        room.blob_poke.notify_one();
        Ok(())
    }
}

impl Inner {
    /// Whether an image that just appeared in the log should wait to be asked for rather
    /// than be fetched now.
    pub(super) fn hold_image(&self, st: &RoomState, author: &PublicKey, size: u32, ts: u64) -> bool {
        let person = st.person_of(author);
        if person == self.person() {
            return false;
        }
        let policy = self.policy();
        if size > policy.auto_image_bytes || now_ms().saturating_sub(ts) > policy.auto_image_age {
            return true;
        }
        // One person can only have so much fetched for them in a day.
        let daily = policy.person_daily_bytes as f64;
        let mut budgets = lock(&self.image_budget);
        let budget = budgets
            .entry(person)
            .or_insert_with(|| Bucket::new(daily, daily / 86_400.0));
        !budget.try_take(size as f64)
    }

    pub(super) fn blob_path(&self, hash: &BlobHash) -> PathBuf {
        self.blob_dir.join(to_hex(hash))
    }

    pub(super) fn write_blob(&self, hash: &BlobHash, data: &[u8]) -> Result<()> {
        let path = self.blob_path(hash);
        if !path.exists() {
            // Written under another name first, so a crash cannot leave half an image behind.
            let tmp = self.blob_dir.join(format!("{}.part", to_hex(hash)));
            std::fs::write(&tmp, data)?;
            std::fs::rename(&tmp, &path)?;
        }
        Ok(())
    }

    /// Marks an image as present and tells the UI, for every room that shows it.
    pub(super) fn blob_arrived(&self, hash: &BlobHash) -> Result<()> {
        let rooms = lock(&self.store).set_blob_have(hash, now_ms())?;
        for room in rooms {
            let _ = self.ui.send(UiEvent::Image {
                room_id: room.to_string(),
                hash: to_hex(hash),
            });
        }
        Ok(())
    }

    /// Deletes the images that have been here longest until what is left fits the limit in
    /// the settings. They stay in the conversation, to be fetched again if asked for.
    pub(super) fn trim_cache(&self) {
        let cap = self.policy().cache_bytes;
        let store = lock(&self.store);
        let Ok(mut total) = store.blob_bytes() else {
            return;
        };
        while total > cap {
            let batch = store.oldest_blobs(32).unwrap_or_default();
            if batch.is_empty() {
                return;
            }
            for (hash, size) in batch {
                if total <= cap {
                    return;
                }
                if store.drop_blob(&hash).is_err() {
                    return;
                }
                let _ = std::fs::remove_file(self.blob_path(&hash));
                total = total.saturating_sub(size as u64);
            }
        }
    }

    /// Fetches the images the room's log mentions that we do not have, from whoever is
    /// connected. Woken by a new image or a new connection, and tries again now and then.
    pub(super) async fn blob_loop(self: Arc<Self>, room: Arc<Room>) {
        loop {
            let missing = lock(&self.store)
                .missing_blobs(&room.id)
                .unwrap_or_default();
            // Peers that did not answer this round. Version 0.1 never does.
            let mut deaf: HashSet<PublicKey> = HashSet::new();
            for (hash, size) in missing {
                let mut got = self.blob_path(&hash).exists();
                let peers: Vec<(PublicKey, Connection)> = lock(&room.peers)
                    .iter()
                    .map(|(id, p)| (*id, p.conn.clone()))
                    .collect();
                for (id, conn) in peers {
                    if got {
                        break;
                    }
                    if deaf.contains(&id) {
                        continue;
                    }
                    match self.fetch_blob(&conn, &hash, size).await {
                        Ok(found) => got = found,
                        Err(err) => {
                            debug!(peer = %id.fmt_short(), "could not fetch image: {err:#}");
                            deaf.insert(id);
                        }
                    }
                }
                if got {
                    if let Err(err) = self.blob_arrived(&hash) {
                        warn!("failed to record image: {err:#}");
                    }
                    self.trim_cache();
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(BLOB_RETRY) => {}
                _ = room.blob_poke.notified() => {}
            }
        }
    }

    /// Asks one peer for an image. `Ok(false)` if they do not have it either.
    pub(super) async fn fetch_blob(&self, conn: &Connection, hash: &BlobHash, size: u32) -> Result<bool> {
        let (mut send, mut recv) = conn.open_bi().await?;
        let reply = timeout(HANDSHAKE_TIMEOUT, async {
            write_frame(&mut send, &BlobRequest { hash: *hash }).await?;
            let _ = send.finish();
            read_frame::<BlobReply>(&mut recv).await
        })
        .await
        .context("no answer")??;
        let BlobReply::Found { size: theirs } = reply else {
            return Ok(false);
        };
        ensure!(theirs == size as u64, "image is not the size it was announced as");
        let data = timeout(BLOB_TIMEOUT, recv.read_to_end(MAX_IMAGE_BYTES))
            .await
            .context("timed out")??;
        ensure!(
            data.len() == size as usize && blake3::hash(&data).as_bytes() == hash,
            "image does not match its hash"
        );
        self.write_blob(hash, &data)?;
        Ok(true)
    }

    /// Answers a request for an image, if it is one this room refers to and the peer has
    /// not already had more from us than its allowance.
    pub(super) async fn serve_blob(
        &self,
        room: &Room,
        request: &[u8],
        mut send: SendStream,
        upload: &Mutex<Bucket>,
    ) -> Result<()> {
        let req: BlobRequest = postcard::from_bytes(request)?;
        let have = lock(&self.store)
            .blob_ref(&room.id, &req.hash)?
            .is_some_and(|(_, have)| have);
        let size = lock(&self.store)
            .blob_ref(&room.id, &req.hash)?
            .map_or(0, |(size, _)| size);
        let data = match have && lock(upload).try_take(size as f64) {
            true => tokio::fs::read(self.blob_path(&req.hash)).await.ok(),
            false => None,
        };
        match data {
            Some(data) => {
                let size = data.len() as u64;
                write_frame(&mut send, &BlobReply::Found { size }).await?;
                timeout(BLOB_TIMEOUT, send.write_all(&data))
                    .await
                    .context("timed out")??;
            }
            None => write_frame(&mut send, &BlobReply::Missing).await?,
        }
        send.finish()?;
        // Until the other end has it all: dropping the stream first would cut it short.
        let _ = timeout(BLOB_TIMEOUT, send.stopped()).await;
        Ok(())
    }
}
