//! The command surface the UI talks to, as JSON in and JSON out, so that every shell (the
//! desktop app, the browser dev server) exposes exactly the same thing.

use anyhow::{bail, Context, Result};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};

use crate::{ChannelId, ChannelKind, Node};

#[derive(Deserialize)]
struct Name {
    name: String,
}

#[derive(Deserialize)]
struct Code {
    code: String,
}

#[derive(Deserialize)]
struct RoomArg {
    room: String,
}

#[derive(Deserialize)]
struct Requester {
    room: String,
    requester: String,
}

#[derive(Deserialize)]
struct MemberArg {
    room: String,
    member: String,
}

#[derive(Deserialize)]
struct NewChannel {
    room: String,
    kind: ChannelKind,
    name: String,
}

#[derive(Deserialize)]
struct Send {
    room: String,
    channel: ChannelId,
    text: String,
}

#[derive(Deserialize)]
struct SendImage {
    room: String,
    channel: ChannelId,
    /// Base64.
    data: String,
    width: u32,
    height: u32,
    #[serde(default)]
    text: String,
}

#[derive(Deserialize)]
struct ImageArg {
    room: String,
    hash: String,
}

#[derive(Deserialize)]
struct Cursor {
    ts: u64,
    id: String,
}

#[derive(Deserialize)]
struct Page {
    room: String,
    channel: ChannelId,
    before: Option<Cursor>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct VoiceJoin {
    room: String,
    channel: ChannelId,
}

#[derive(Deserialize)]
struct Muted {
    muted: bool,
}

fn args<T: DeserializeOwned>(value: Value) -> Result<T> {
    Ok(serde_json::from_value(value)?)
}

pub async fn dispatch(node: &Node, cmd: &str, a: Value) -> Result<Value> {
    Ok(match cmd {
        "get_state" => json!(node.state()),
        "set_name" => {
            node.set_name(&args::<Name>(a)?.name)?;
            Value::Null
        }
        "create_room" => json!(node.create_room(&args::<Name>(a)?.name).await?),
        "join_room" => json!(node.join_room(&args::<Code>(a)?.code).await?),
        "leave_room" => {
            node.leave_room(&args::<RoomArg>(a)?.room).await?;
            Value::Null
        }
        "approve_join" => {
            let a: Requester = args(a)?;
            node.approve_join(&a.room, &a.requester)?;
            Value::Null
        }
        "deny_join" => {
            let a: Requester = args(a)?;
            node.deny_join(&a.room, &a.requester)?;
            Value::Null
        }
        "remove_member" => {
            let a: MemberArg = args(a)?;
            node.remove_member(&a.room, &a.member)?;
            Value::Null
        }
        "create_channel" => {
            let a: NewChannel = args(a)?;
            node.create_channel(&a.room, a.kind, &a.name)?;
            Value::Null
        }
        "send_message" => {
            let a: Send = args(a)?;
            node.send_message(&a.room, a.channel, &a.text)?;
            Value::Null
        }
        "send_image" => {
            let a: SendImage = args(a)?;
            let data = BASE64.decode(&a.data).context("bad image data")?;
            node.send_image(&a.room, a.channel, &data, a.width, a.height, &a.text)?;
            Value::Null
        }
        "get_image" => {
            let a: ImageArg = args(a)?;
            let (mime, data) = node.image(&a.room, &a.hash).await?;
            json!({ "mime": mime, "data": BASE64.encode(data) })
        }
        "link_start" => json!({ "code": node.link_start()? }),
        "link_cancel" => {
            node.link_cancel();
            Value::Null
        }
        "link_join" => {
            node.link_join(&args::<Code>(a)?.code).await?;
            Value::Null
        }
        "get_messages" => {
            let a: Page = args(a)?;
            let before = a.before.map(|c| (c.ts, c.id));
            json!(node.messages(&a.room, a.channel, before, a.limit.unwrap_or(100))?)
        }
        "voice_join" => {
            let a: VoiceJoin = args(a)?;
            node.voice_join(&a.room, a.channel)?;
            Value::Null
        }
        "voice_leave" => {
            node.voice_leave();
            Value::Null
        }
        "voice_set_muted" => {
            node.voice_set_muted(args::<Muted>(a)?.muted);
            Value::Null
        }
        other => bail!("unknown command: {other}"),
    })
}
