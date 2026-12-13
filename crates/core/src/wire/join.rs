//! `tincan/join/1`: someone who wants in, to the room's own endpoint.

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::{
    event::{DeviceCert, SignedEvent},
    ids::{DeviceId, InviteToken},
};

/// Sent by someone who wants in, to the room's own endpoint.
#[derive(Clone, Serialize, Deserialize)]
pub struct JoinRequest {
    pub name: String,
    /// Present when this is another device of someone, who may already be a member.
    pub cert: Option<DeviceCert>,
    /// The replaceable part of the invite code the joiner was given, if it had one.
    pub token: Option<InviteToken>,
}

/// Whether there is an invite token, not what it is.
impl std::fmt::Debug for JoinRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JoinRequest")
            .field("name", &self.name)
            .field("cert", &self.cert)
            .field("token", &self.token.is_some())
            .finish()
    }
}

/// What version 0.2 sent. Older versions ignore the fields that came after theirs.
#[derive(Deserialize)]
struct JoinRequestV2 {
    name: String,
    cert: Option<DeviceCert>,
}

/// What version 0.1 sent.
#[derive(Deserialize)]
struct JoinRequestV1 {
    name: String,
}

impl JoinRequest {
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if let Ok(req) = postcard::from_bytes::<JoinRequest>(bytes) {
            return Ok(req);
        }
        if let Ok(old) = postcard::from_bytes::<JoinRequestV2>(bytes) {
            return Ok(Self {
                name: old.name,
                cert: old.cert,
                token: None,
            });
        }
        let old: JoinRequestV1 = postcard::from_bytes(bytes)?;
        Ok(Self {
            name: old.name,
            cert: None,
            token: None,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum JoinReply {
    /// Sent straight away; the request is now waiting for the owner.
    Info {
        room_name: String,
    },
    Approved {
        admit: SignedEvent,
        /// The device that answered, for the joiner to connect to first. The room's log
        /// then says which device the room was made on (`RoomMeta`).
        owner: DeviceId,
        room_name: String,
    },
    Denied,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_requests_of_every_version_decode() {
        #[derive(Serialize)]
        struct V1 {
            name: String,
        }
        #[derive(Serialize)]
        struct V2 {
            name: String,
            cert: Option<DeviceCert>,
        }
        let v1 = postcard::to_stdvec(&V1 { name: "a".into() }).unwrap();
        assert!(JoinRequest::decode(&v1).unwrap().token.is_none());
        let v2 = postcard::to_stdvec(&V2 {
            name: "b".into(),
            cert: None,
        })
        .unwrap();
        assert_eq!(JoinRequest::decode(&v2).unwrap().name, "b");
        let v3 = postcard::to_stdvec(&JoinRequest {
            name: "c".into(),
            cert: None,
            token: Some([7; 8]),
        })
        .unwrap();
        assert_eq!(JoinRequest::decode(&v3).unwrap().token, Some([7; 8]));
        // And an older version reading the newest form sees what it knows.
        assert_eq!(
            postcard::from_bytes::<JoinRequestV2>(&v3).unwrap().name,
            "c"
        );
    }
}
