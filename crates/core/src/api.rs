//! The command surface the UI talks to, as JSON in and JSON out, so that every shell (the
//! desktop app, the browser dev server) exposes exactly the same thing.
//!
//! [`Command`] is the whole list, with what each takes. To add a command, add a variant
//! and its arm in [`run`]; both shells have it at once.

use anyhow::{Context, Result};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    error::Code,
    event::ChannelKind,
    ids::{parse_device, parse_hash, parse_person, parse_room, ChannelId},
    node::{Node, Picture},
};

/// A failed command, as the interface gets it: `code` to act on, `message` to show.
#[derive(Debug, Clone, Serialize)]
pub struct ApiError {
    pub code: &'static str,
    pub message: String,
}

impl From<anyhow::Error> for ApiError {
    fn from(err: anyhow::Error) -> Self {
        ApiError {
            code: Code::of(&err).as_str(),
            message: format!("{err:#}"),
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// Where a page of messages ends: the `ts` and `id` of the message after it.
#[derive(Debug, Deserialize)]
pub struct Cursor {
    ts: u64,
    id: String,
}

/// Everything the interface can ask of the core. IDs are hex strings; pictures base64.
// No `Debug`: a command can carry a password, a link code or an invite code.
#[derive(Deserialize)]
#[serde(tag = "cmd", content = "args", rename_all = "snake_case")]
pub enum Command {
    GetState {},
    SetName {
        name: String,
    },

    CreateRoom {
        name: String,
    },
    JoinRoom {
        code: String,
    },
    LeaveRoom {
        room: String,
    },
    /// Which chatroom the person is looking at, if any.
    SetFocus {
        room: Option<String>,
    },

    // Only for a chatroom's owner. `requester` is a device, `member` a person.
    ApproveJoin {
        room: String,
        requester: String,
    },
    DenyJoin {
        room: String,
        requester: String,
    },
    RemoveMember {
        room: String,
        member: String,
        /// Also delete what they wrote, for everyone.
        #[serde(default)]
        purge: bool,
    },
    CreateChannel {
        room: String,
        kind: ChannelKind,
        name: String,
    },
    ResetInvite {
        room: String,
    },
    SetAccepting {
        room: String,
        accepting: bool,
    },
    ForgetDeclined {
        room: String,
    },

    SendMessage {
        room: String,
        channel: ChannelId,
        text: String,
    },
    SendImage {
        room: String,
        channel: ChannelId,
        data: String,
        width: u32,
        height: u32,
        #[serde(default)]
        text: String,
        /// A small preview of the image, itself an image.
        #[serde(default)]
        thumb: String,
    },
    GetMessages {
        room: String,
        channel: ChannelId,
        before: Option<Cursor>,
        limit: Option<usize>,
    },
    GetImage {
        room: String,
        hash: String,
    },
    /// Asks for an image that was being held back.
    FetchImage {
        room: String,
        hash: String,
    },

    VoiceJoin {
        room: String,
        channel: ChannelId,
    },
    VoiceLeave {},
    VoiceSetMuted {
        muted: bool,
    },

    LinkStart {},
    LinkCancel {
        code: Option<String>,
    },
    LinkJoin {
        code: String,
    },

    GetSecurity {},
    SetPassword {
        current: Option<String>,
        new: Option<String>,
    },

    GetSettings {},
    /// `settings`: an object with any of the fields of `Settings`.
    SetSettings {
        settings: Value,
    },
    SetVolume {
        person: String,
        volume: u32,
    },
    SetIgnored {
        person: String,
        ignored: bool,
    },
    SetRoomMuted {
        room: String,
        muted: bool,
    },
}

/// Runs the command named `cmd` with the JSON `args` the interface sent.
pub async fn dispatch(node: &Node, cmd: &str, args: Value) -> Result<Value, ApiError> {
    let args = match args {
        Value::Null => json!({}),
        other => other,
    };
    let command: Command =
        serde_json::from_value(json!({ "cmd": cmd, "args": args })).map_err(|err| ApiError {
            code: Code::Other.as_str(),
            message: format!("{cmd}: {err}"),
        })?;
    Ok(run(node, command).await?)
}

/// For a command that answers nothing.
fn done(_: ()) -> Value {
    Value::Null
}

pub async fn run(node: &Node, command: Command) -> Result<Value> {
    use Command::*;
    Ok(match command {
        GetState {} => json!(node.state()),
        SetName { name } => done(node.set_name(&name)?),

        CreateRoom { name } => json!(node.create_room(&name).await?),
        JoinRoom { code } => json!(node.join_room(&code).await?),
        LeaveRoom { room } => done(node.leave_room(&parse_room(&room)?).await?),
        SetFocus { room } => {
            // A room that is not one is no room: the interface may be a step behind.
            node.set_focus(room.and_then(|room| parse_room(&room).ok()));
            Value::Null
        }

        ApproveJoin { room, requester } => done(
            node.approve_join(&parse_room(&room)?, &parse_device(&requester)?)
                .await?,
        ),
        DenyJoin { room, requester } => done(
            node.deny_join(&parse_room(&room)?, &parse_device(&requester)?)
                .await?,
        ),
        RemoveMember {
            room,
            member,
            purge,
        } => done(
            node.remove_member(&parse_room(&room)?, &parse_person(&member)?, purge)
                .await?,
        ),
        CreateChannel { room, kind, name } => done(
            node.create_channel(&parse_room(&room)?, kind, &name)
                .await?,
        ),
        ResetInvite { room } => json!(node.reset_invite(&parse_room(&room)?)?),
        SetAccepting { room, accepting } => {
            done(node.set_accepting(&parse_room(&room)?, accepting)?)
        }
        ForgetDeclined { room } => done(node.forget_declined(&parse_room(&room)?)?),

        SendMessage {
            room,
            channel,
            text,
        } => done(node.send_message(&parse_room(&room)?, channel, &text)?),
        SendImage {
            room,
            channel,
            data,
            width,
            height,
            text,
            thumb,
        } => {
            let picture = Picture {
                data: BASE64.decode(&data).context("bad image data")?,
                width,
                height,
                text,
                // A preview that does not decode is left out rather than failing the send.
                thumb: BASE64.decode(&thumb).unwrap_or_default(),
            };
            done(
                node.send_image(&parse_room(&room)?, channel, picture)
                    .await?,
            )
        }
        GetMessages {
            room,
            channel,
            before,
            limit,
        } => {
            let before = before.map(|c| (c.ts, c.id));
            json!(node.messages(&parse_room(&room)?, channel, before, limit.unwrap_or(100))?)
        }
        GetImage { room, hash } => {
            let (mime, data) = node.image(&parse_room(&room)?, &parse_hash(&hash)?).await?;
            json!({ "mime": mime, "data": BASE64.encode(data) })
        }
        FetchImage { room, hash } => {
            done(node.fetch_image(&parse_room(&room)?, &parse_hash(&hash)?)?)
        }

        VoiceJoin { room, channel } => done(node.voice_join(&parse_room(&room)?, channel)?),
        VoiceLeave {} => {
            node.voice_leave();
            Value::Null
        }
        VoiceSetMuted { muted } => {
            node.voice_set_muted(muted);
            Value::Null
        }

        LinkStart {} => json!(node.link_start()?),
        LinkCancel { code } => {
            node.link_cancel(code.as_deref());
            Value::Null
        }
        LinkJoin { code } => done(node.link_join(&code).await?),

        GetSecurity {} => json!({ "password": node.has_password()? }),
        SetPassword { current, new } => done(
            node.set_password(current.as_deref(), new.as_deref())
                .await?,
        ),

        GetSettings {} => json!(node.settings()),
        SetSettings { settings } => json!(node.set_settings(settings)?),
        SetVolume { person, volume } => json!(node.set_volume(&parse_person(&person)?, volume)?),
        SetIgnored { person, ignored } => {
            json!(node.set_ignored(&parse_person(&person)?, ignored)?)
        }
        SetRoomMuted { room, muted } => json!(node.set_room_muted(&parse_room(&room)?, muted)?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(cmd: &str, args: Value) -> Result<Command, serde_json::Error> {
        serde_json::from_value(json!({ "cmd": cmd, "args": args }))
    }

    #[test]
    fn commands_are_read_as_the_interface_sends_them() {
        assert!(matches!(
            parse("get_state", json!({})),
            Ok(Command::GetState {})
        ));
        assert!(matches!(
            parse("remove_member", json!({ "room": "r", "member": "m" })),
            Ok(Command::RemoveMember { purge: false, .. })
        ));
        assert!(matches!(
            parse(
                "create_channel",
                json!({ "room": "r", "kind": "voice", "name": "n" })
            ),
            Ok(Command::CreateChannel {
                kind: ChannelKind::Voice,
                ..
            })
        ));
        assert!(matches!(
            parse("link_cancel", json!({})),
            Ok(Command::LinkCancel { code: None })
        ));
        assert!(matches!(
            parse(
                "get_messages",
                json!({ "room": "r", "channel": 7, "before": { "ts": 1, "id": "a:1" } })
            ),
            Ok(Command::GetMessages {
                channel: 7,
                before: Some(_),
                limit: None,
                ..
            })
        ));
        assert!(parse("no_such_thing", json!({})).is_err());
        assert!(parse("set_name", json!({})).is_err());
    }
}
