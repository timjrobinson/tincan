//! Pictures: the files, fetching what the log mentions, serving them to members.
//!
//! The log holds only a picture's hash and size. The bytes are a file named by the hash
//! in `images/`; `store/blobs.rs` records which room refers to which and what we have.
//! A file is only ever put in place whole and checked (hash, size, type, pixel count).

use super::*;

const BLOB_RETRY: Duration = Duration::from_secs(60);
/// The longest a transfer may go without a single byte moving.
const BLOB_IDLE: Duration = Duration::from_secs(30);
const BLOB_CHUNK: usize = 64 * 1024;
/// Bytes a second below which a peer is given up on for this image and another asked.
const BLOB_SLOWEST: f64 = 16.0 * 1024.0;

impl Node {
    /// An image's type and bytes, once it has arrived (`Code::NotHere` until then).
    pub async fn image(&self, room: &RoomId, hash: &BlobHash) -> Result<(&'static str, Vec<u8>)> {
        let not_here = || Code::NotHere.error("this image has not arrived yet");
        let have = lock(&self.0.store)
            .blob_ref(room, hash)?
            .is_some_and(|blob| blob.have);
        if !have {
            return Err(not_here());
        }
        let data = match tokio::fs::read(self.0.blob_path(hash)).await {
            Ok(data) => data,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                // The file is gone though the table said otherwise: have it fetched again.
                self.0.blob_lost(hash);
                return Err(not_here());
            }
            Err(err) => return Err(err.into()),
        };
        let mime = image_mime(&data).context("not an image")?;
        // A small file can still unpack into more memory than there is.
        ensure!(
            image_fits(&data, u32::MAX, MAX_IMAGE_PIXELS),
            "this image has too many pixels to show safely"
        );
        Ok((mime, data))
    }

    /// Fetches an image that was held back for being too big, too old or one of too many.
    pub fn fetch_image(&self, room: &RoomId, hash: &BlobHash) -> Result<()> {
        let room = self.0.room(room)?;
        ensure!(
            lock(&self.0.store).want_blob(&room.id, hash)?,
            "no such image"
        );
        room.blob_poke.notify_one();
        Ok(())
    }
}

impl Inner {
    /// Whether an image that just appeared in the log should wait to be asked for rather
    /// than be fetched now.
    pub(super) fn hold_image(&self, st: &RoomState, author: &Author, size: u32, ts: u64) -> bool {
        // Only members post pictures: the author is a device.
        let person = st.person_of(&author.as_device());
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
        if budgets.len() >= 4096 {
            budgets.clear();
        }
        let budget = budgets
            .entry(person)
            .or_insert_with(|| Bucket::new(daily, daily / 86_400.0));
        !budget.try_take(size as f64)
    }

    pub(super) fn blob_path(&self, hash: &BlobHash) -> PathBuf {
        self.blob_dir.join(to_hex(hash))
    }

    /// Puts an image's bytes in place under its hash. Written under another name first,
    /// one of its own, so that neither a crash nor a second writer of the same image can
    /// leave half a file there.
    pub(super) fn write_blob(&self, hash: &BlobHash, data: &[u8]) -> Result<()> {
        let path = self.blob_path(hash);
        if path.exists() {
            return Ok(());
        }
        let tmp = self.blob_dir.join(format!(
            "{}.{:016x}.part",
            to_hex(hash),
            rand::random::<u64>()
        ));
        let written = std::fs::write(&tmp, data).and_then(|()| std::fs::rename(&tmp, &path));
        if written.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        Ok(written?)
    }

    pub(super) async fn remove_blobs(&self, hashes: Vec<BlobHash>) {
        for hash in hashes {
            let _ = tokio::fs::remove_file(self.blob_path(&hash)).await;
        }
    }

    /// Marks an image as present and tells the UI, for every room that shows it. `via`
    /// is the room whose member it came from.
    pub(super) fn blob_arrived(&self, hash: &BlobHash, via: Option<&RoomId>) -> Result<()> {
        let rooms = lock(&self.store).set_blob_have(hash, via, now_ms())?;
        for room in rooms {
            self.emit(UiEvent::Image {
                room_id: room.to_string(),
                hash: to_hex(hash),
            });
        }
        Ok(())
    }

    /// An image's file turned out not to be there. It is wanted again.
    pub(super) fn blob_lost(&self, hash: &BlobHash) {
        if let Err(err) = lock(&self.store).drop_blob(hash, false) {
            warn!("failed to record a missing image: {err:#}");
        }
        for room in lock(&self.rooms).values() {
            room.blob_poke.notify_one();
        }
    }

    /// At start: what the table says is here is checked against the files, and parts of
    /// files left by a crash are cleared away.
    pub(super) fn reconcile_blobs(&self) {
        let present = lock(&self.store).present_blobs().unwrap_or_default();
        let missing: Vec<BlobHash> = present
            .into_iter()
            .filter(|hash| !self.blob_path(hash).exists())
            .collect();
        if !missing.is_empty() {
            warn!("{} images are missing from the image folder", missing.len());
            let store = lock(&self.store);
            for hash in &missing {
                if let Err(err) = store.drop_blob(hash, false) {
                    warn!("failed to record a missing image: {err:#}");
                }
            }
        }
        if let Ok(files) = std::fs::read_dir(&self.blob_dir) {
            for file in files.flatten() {
                if file.path().extension().is_some_and(|ext| ext == "part") {
                    let _ = std::fs::remove_file(file.path());
                }
            }
        }
    }

    /// Once, after updating from a version that kept whatever bytes matched a hash: what
    /// is not a picture we would show is deleted, and no longer handed to others.
    pub(super) fn vet_blobs(self: &Arc<Self>) {
        if lock(&self.store)
            .kv_get(keys::BLOBS_VETTED)
            .ok()
            .flatten()
            .is_some()
        {
            return;
        }
        let inner = self.clone();
        self.spawn_task(async move {
            let done = tokio::task::spawn_blocking(move || -> Result<()> {
                let present = lock(&inner.store).present_blobs()?;
                for hash in present {
                    let path = inner.blob_path(&hash);
                    let Ok(data) = std::fs::read(&path) else {
                        continue;
                    };
                    let usable = blake3::hash(&data).as_bytes() == &hash
                        && image_mime(&data).is_some()
                        && image_fits(&data, u32::MAX, MAX_IMAGE_PIXELS);
                    if !usable {
                        lock(&inner.store).drop_blob(&hash, true)?;
                        let _ = std::fs::remove_file(&path);
                    }
                }
                lock(&inner.store).kv_set(keys::BLOBS_VETTED, &[1])
            })
            .await;
            match done {
                Ok(Ok(())) => {}
                Ok(Err(err)) => warn!("could not check the stored images: {err:#}"),
                Err(err) => warn!("could not check the stored images: {err}"),
            }
        });
    }

    /// Deletes images until what is left fits the limit in the settings: other people's
    /// before our own, and of each the ones that have been here longest. They stay in
    /// the conversation, to be fetched again if asked for.
    pub(super) fn trim_cache(&self) {
        let cap = self.policy().cache_bytes;
        let mut gone = Vec::new();
        {
            let store = lock(&self.store);
            let Ok(mut total) = store.blob_bytes() else {
                return;
            };
            'trim: while total > cap {
                let batch = store.oldest_blobs(32).unwrap_or_default();
                if batch.is_empty() {
                    break;
                }
                for (hash, size) in batch {
                    if total <= cap || store.drop_blob(&hash, true).is_err() {
                        break 'trim;
                    }
                    gone.push(hash);
                    total = total.saturating_sub(size as u64);
                }
            }
        }
        for hash in gone {
            let _ = std::fs::remove_file(self.blob_path(&hash));
        }
    }

    /// Fetches the images the room's log mentions that we do not have, from whoever is
    /// connected. Woken by a new image or a new connection, and tries again now and then.
    pub(super) async fn blob_loop(self: Arc<Self>, room: Arc<Room>) {
        // Where the round of peers last stopped, so that one slow or unwilling member is
        // not always the first asked.
        let mut turn = 0usize;
        loop {
            let missing = lock(&self.store)
                .missing_blobs(&room.id)
                .unwrap_or_default();
            // Peers that did not answer this round. Version 0.1 never does.
            let mut deaf: HashSet<DeviceId> = HashSet::new();
            for (hash, size) in missing {
                // Here already, from another chatroom: shown, and not fetched again.
                let had = self.blob_path(&hash).exists();
                let mut got = had;
                let mut refused = false;
                let mut peers: Vec<(DeviceId, Connection)> = lock(&room.peers)
                    .iter()
                    .filter(|(_, p)| !p.revoked)
                    .map(|(id, p)| (*id, p.conn.clone()))
                    .collect();
                peers.sort_by_key(|(id, _)| *id);
                if !peers.is_empty() {
                    turn = turn.wrapping_add(1);
                    let at = turn % peers.len();
                    peers.rotate_left(at);
                }
                for (id, conn) in peers {
                    if got || refused {
                        break;
                    }
                    if deaf.contains(&id) {
                        continue;
                    }
                    match self.fetch_blob(&conn, &hash, size).await {
                        Ok(Fetched::Yes) => got = true,
                        Ok(Fetched::NotThere) => {}
                        Ok(Fetched::Unusable) => refused = true,
                        Err(err) => {
                            debug!(peer = %id.fmt_short(), "could not fetch image: {err:#}");
                            deaf.insert(id);
                        }
                    }
                }
                if refused {
                    // What the hash names is not a picture we can show. Not asked for again.
                    if let Err(err) = lock(&self.store).hold_blob(&room.id, &hash) {
                        warn!("failed to set an image aside: {err:#}");
                    }
                } else if got {
                    // Only what a member of this room gave us is given to its members.
                    if let Err(err) = self.blob_arrived(&hash, (!had).then_some(&room.id)) {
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

    /// Asks one peer for an image.
    async fn fetch_blob(&self, conn: &Connection, hash: &BlobHash, size: u32) -> Result<Fetched> {
        let (mut send, mut recv) = timeout(HANDSHAKE_TIMEOUT, conn.open_bi())
            .await
            .context("no stream")??;
        let reply = timeout(HANDSHAKE_TIMEOUT, async {
            write_frame(&mut send, &BlobRequest { hash: *hash }).await?;
            let _ = send.finish();
            read_frame::<BlobReply>(&mut recv).await
        })
        .await
        .context("no answer")??;
        let BlobReply::Found { size: theirs } = reply else {
            return Ok(Fetched::NotThere);
        };
        ensure!(
            theirs == size as u64 && size as usize <= MAX_IMAGE_BYTES,
            "image is not the size it was announced as"
        );
        // Read as it comes, giving up only when nothing has moved for a while: a slow
        // connection is not a dead one, and a dead one does not hold us for minutes.
        // Nor does one that only ever trickles: the others wait behind this one.
        let started = Instant::now();
        let allowed = BLOB_IDLE + Duration::from_secs_f64(size as f64 / BLOB_SLOWEST);
        let mut data = Vec::with_capacity(size as usize);
        while data.len() < size as usize {
            ensure!(started.elapsed() < allowed, "too slow");
            let want = (size as usize - data.len()).min(BLOB_CHUNK);
            let chunk = timeout(BLOB_IDLE, recv.read_chunk(want))
                .await
                .context("stalled")??
                .context("cut short")?;
            data.extend_from_slice(&chunk);
        }
        let hash = *hash;
        // Hashing and looking inside eight megabytes is not for an async thread.
        let (data, usable) = tokio::task::spawn_blocking(move || {
            let matches = blake3::hash(&data).as_bytes() == &hash;
            let usable = matches
                && image_mime(&data).is_some()
                && image_fits(&data, u32::MAX, MAX_IMAGE_PIXELS);
            (matches.then_some(data), usable)
        })
        .await?;
        let data = data.context("image does not match its hash")?;
        if !usable {
            return Ok(Fetched::Unusable);
        }
        let inner_path = self.blob_path(&hash);
        let tmp = self.blob_dir.join(format!(
            "{}.{:016x}.part",
            to_hex(&hash),
            rand::random::<u64>()
        ));
        let written = async {
            tokio::fs::write(&tmp, &data).await?;
            tokio::fs::rename(&tmp, &inner_path).await
        }
        .await;
        if written.is_err() {
            let _ = tokio::fs::remove_file(&tmp).await;
        }
        written?;
        Ok(Fetched::Yes)
    }

    /// Answers a request for an image, if it is one this room refers to, its bytes came
    /// to us through this room, and the peer has not already had more from us than its
    /// allowance.
    pub(super) async fn serve_blob(
        &self,
        room: &Room,
        request: &[u8],
        mut send: SendStream,
        budget: &Budget,
    ) -> Result<()> {
        let req: BlobRequest = postcard::from_bytes(request)?;
        let blob = lock(&self.store).blob_ref(&room.id, &req.hash)?;
        let data = match blob {
            // Not merely on disk: an image another room has is not this room's to ask for.
            Some(blob)
                if blob.have
                    && blob.servable
                    && lock(&budget.upload).try_take(blob.size as f64) =>
            {
                match tokio::fs::read(self.blob_path(&req.hash)).await {
                    Ok(data) => Some(data),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                        self.blob_lost(&req.hash);
                        None
                    }
                    Err(_) => None,
                }
            }
            _ => None,
        };
        match data {
            Some(data) => {
                let size = data.len() as u64;
                write_frame(&mut send, &BlobReply::Found { size }).await?;
                for chunk in data.chunks(BLOB_CHUNK) {
                    timeout(BLOB_IDLE, send.write_all(chunk))
                        .await
                        .context("stalled")??;
                }
            }
            None => write_frame(&mut send, &BlobReply::Missing).await?,
        }
        send.finish()?;
        // Until the other end has it all: dropping the stream first would cut it short.
        let _ = timeout(BLOB_IDLE, send.stopped()).await;
        Ok(())
    }
}

enum Fetched {
    Yes,
    /// The peer does not have it either.
    NotThere,
    /// The bytes are what the hash names, and not a picture we can show.
    Unusable,
}
