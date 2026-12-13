//! What goes between devices: three protocols, each length-prefixed postcard frames on a
//! bidirectional stream. The messages are positional, and old versions are still out
//! there: a field may be added at the end of a message (older readers ignore the tail,
//! and `decode` reads the shorter form), a variant never.

mod join;
mod link;
mod peer;

use anyhow::{ensure, Result};
use iroh::endpoint::{RecvStream, SendStream};
use serde::{de::DeserializeOwned, Serialize};

pub use join::*;
pub use link::*;
pub use peer::*;

pub const ALPN_PEER: &[u8] = b"tincan/peer/1";
pub const ALPN_JOIN: &[u8] = b"tincan/join/1";
pub const ALPN_LINK: &[u8] = b"tincan/link/1";
pub const MAX_FRAME: usize = 1024 * 1024;

pub async fn write_frame<T: Serialize>(send: &mut SendStream, msg: &T) -> Result<()> {
    let bytes = postcard::to_stdvec(msg)?;
    write_frame_bytes(send, &bytes).await
}

pub async fn write_frame_bytes(send: &mut SendStream, bytes: &[u8]) -> Result<()> {
    ensure!(bytes.len() <= MAX_FRAME, "frame too large");
    send.write_all(&(bytes.len() as u32).to_le_bytes()).await?;
    send.write_all(bytes).await?;
    Ok(())
}

/// One frame, its length checked before anything is set aside for it.
pub async fn read_frame_bytes(recv: &mut RecvStream) -> Result<Vec<u8>> {
    let mut len = [0u8; 4];
    recv.read_exact(&mut len).await?;
    let len = u32::from_le_bytes(len) as usize;
    ensure!(len <= MAX_FRAME, "frame too large");
    let mut buf = vec![0u8; len];
    recv.read_exact(&mut buf).await?;
    Ok(buf)
}

pub async fn read_frame<T: DeserializeOwned>(recv: &mut RecvStream) -> Result<T> {
    Ok(postcard::from_bytes(&read_frame_bytes(recv).await?)?)
}

#[cfg(test)]
mod noise {
    use rand::Rng;

    /// Whatever arrives from the network, a decoder answers and does not panic or run
    /// away. Random bytes, and real messages cut short or damaged.
    #[test]
    fn decoders_survive_anything() {
        let mut rng = rand::rng();
        for round in 0..20_000 {
            let len = rng.random_range(0..if round % 50 == 0 { 4096 } else { 96 });
            let mut bytes = vec![0u8; len];
            rng.fill(&mut bytes[..]);
            // Low numbers first makes more of them get past the variant tag.
            if let Some(first) = bytes.first_mut() {
                *first %= 12;
            }
            let _ = super::peer::PeerMsg::decode(&bytes);
            let _ = super::peer::VoiceNote::decode(&bytes);
            let _ = super::join::JoinRequest::decode(&bytes);
            let _ = super::link::LinkMsg::decode(&bytes);
            let _ = postcard::from_bytes::<crate::event::EventBody>(&bytes);
            let _ = crate::image::image_dimensions(&bytes);
            let _ = crate::image::image_mime(&bytes);
        }
        // Picture headers that are right at the start and nonsense after.
        for head in [
            &b"\x89PNG\r\n\x1a\n"[..],
            b"GIF89a",
            b"\xff\xd8\xff",
            b"RIFF\0\0\0\0WEBPVP8 ",
            b"RIFF\0\0\0\0WEBPVP8L",
            b"RIFF\0\0\0\0WEBPVP8X",
        ] {
            for _ in 0..5_000 {
                let mut bytes = head.to_vec();
                let more = rng.random_range(0..64);
                bytes.extend((0..more).map(|_| rng.random::<u8>()));
                let _ = crate::image::image_dimensions(&bytes);
            }
        }
    }
}

#[cfg(test)]
mod pinned {
    //! The bytes of what is sent and stored, for fixed keys, as they were before the IDs
    //! became types of their own (`ids.rs`): the expected values were taken from the code
    //! as it was then, when every ID was a bare `PublicKey`. If one of these changes, old
    //! and new no longer agree about what an event or a message is: do not change the
    //! expected values.

    use iroh::SecretKey;
    use serde::Serialize;

    use super::*;
    use crate::{
        event::{ChannelKind, DeviceCert, Event, EventBody, SignedEvent},
        ids::{to_hex, Asker, Author, DeviceId, PersonId, RoomId},
        store::{keys, SecretBytes},
    };

    fn key(n: u8) -> SecretKey {
        SecretKey::from_bytes(&[n; 32])
    }

    fn device_of(key: &SecretKey) -> DeviceId {
        DeviceId::from_key(key.public())
    }

    fn person(key: &SecretKey) -> PersonId {
        PersonId::from_key(key.public())
    }

    fn author(key: &SecretKey) -> Author {
        Author::from_key(key.public())
    }

    /// The length and the BLAKE3 hash of a value's postcard encoding.
    fn pin(value: &impl Serialize) -> String {
        let bytes = postcard::to_stdvec(value).unwrap();
        format!(
            "{} {}",
            bytes.len(),
            to_hex(blake3::hash(&bytes).as_bytes())
        )
    }

    #[test]
    fn the_bytes_on_the_wire_and_on_disk_are_what_they_were() {
        let (room, ann, phone, ben) = (key(1), key(2), key(3), key(4));
        let id = RoomId::from_key(room.public());
        let signed = |key: &SecretKey, seq: u64, body: EventBody| {
            SignedEvent::create(
                &id,
                key,
                seq,
                &Event {
                    ts: 1_700_000_000_000 + seq,
                    body,
                },
            )
            .unwrap()
        };
        let cert = DeviceCert::create(&ann, device_of(&phone));

        // Every kind of event that names somebody, by the room and by a member. The
        // signatures are in the bytes, so what is signed is pinned with them.
        let meta = signed(
            &room,
            0,
            EventBody::RoomMeta {
                name: "Room".into(),
                owner: device_of(&ann),
            },
        );
        let admit = signed(
            &room,
            1,
            EventBody::Admit {
                member: device_of(&ann),
                name: "Ann".into(),
            },
        );
        let device = signed(
            &room,
            2,
            EventBody::AdmitDevice {
                device: device_of(&phone),
                person: person(&ann),
                name: "Ann".into(),
            },
        );
        let remove = signed(
            &room,
            3,
            EventBody::Remove {
                member: device_of(&ben),
                upto: 9,
            },
        );
        let proof = signed(&phone, 0, EventBody::Cert { cert: cert.clone() });
        let said = signed(
            &phone,
            1,
            EventBody::Message {
                channel: 7,
                text: "hello".into(),
            },
        );
        assert_eq!(
            to_hex(&postcard::to_stdvec(&device).unwrap()),
            "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c024b82d095ffbc3107ed4928c628d1c2c6eae90338905995612959273a5c63f93636c14614ac8737d18139770ea87d175f56a35466c34c7ecccb8d8a91b4ee37a25df60f5b8fc9b39403416e6e5c8c9e11f09318530701ec2ab71c10e3baff2994b807fbb1d20c9d621cacf384c6e3117b9461140422a06500114f50b9a05b9cb05083508f2c9d2b4f97509b01"
        );
        assert_eq!(
            pin(&meta),
            "142 cbf5ba7a8f83fbc4c2347a195ee61b48e73b8133be29d0f67e451aa4ce3bf353"
        );
        assert_eq!(
            pin(&admit),
            "141 2ff20e577679edf781aff9799b2805c01c8e29dc8652d3919d690565ca58343a"
        );
        assert_eq!(
            pin(&remove),
            "138 c5baf4d4572fd4a90cdb55153d015a207f3407e503c5cc0db39ada5010d56fef"
        );
        assert_eq!(
            pin(&proof),
            "234 199674362b0633a525f78cfb11071cd5b5021b09af7945f062539ede50d5829d"
        );
        assert_eq!(
            pin(&said),
            "112 45876604df47f99fc24ba1d795181167d6719792af560d405dea8e67be8abcb9"
        );
        assert_eq!(
            pin(&cert),
            "128 fea5a1e65d7f0fba7059c88e01befa234bb22982b81503956a4828fd3c6d1d6e"
        );

        // The member protocol.
        let have = PeerMsg::Have {
            heads: vec![(id.as_author(), 4), (author(&ann), 12), (author(&phone), 2)],
        };
        assert_eq!(
            to_hex(&postcard::to_stdvec(&have).unwrap()),
            "01038a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c048139770ea87d175f56a35466c34c7ecccb8d8a91b4ee37a25df60f5b8fc9b3940ced4928c628d1c2c6eae90338905995612959273a5c63f93636c14614ac8737d102"
        );
        assert_eq!(
            pin(&PeerMsg::Hello {
                room: id,
                admit: admit.clone()
            }),
            "174 195b086953cd6ea49a61c27a3887d71916e10af0ba8ab1aca4996707689234bf"
        );
        assert_eq!(
            pin(&PeerMsg::Events(vec![device.clone(), said.clone()])),
            "287 0c1a965d580317167b5c5f9277d3cbabb549bc13156496947258d45e8fef194e"
        );
        assert_eq!(
            pin(&VoiceNote::create(&id, &phone, Some(8), true, 77)),
            "100 3131a5103a10ceeeda3205f15b34e54bd608d930d70dde98d1440c14639dc8f0"
        );

        // The join protocol.
        let ask = JoinRequest {
            name: "Ann".into(),
            cert: Some(cert.clone()),
            token: Some([9; 8]),
        };
        assert_eq!(
            to_hex(&postcard::to_stdvec(&ask).unwrap()),
            "03416e6e018139770ea87d175f56a35466c34c7ecccb8d8a91b4ee37a25df60f5b8fc9b394ed4928c628d1c2c6eae90338905995612959273a5c63f93636c14614ac8737d165df1700b389cec932df8f6765dfca413ccb57c0b65e6b201a8dfce015a1de12647137c02a8713b5537649d87715868985f144715f084354dc5e1f2270b95202010909090909090909"
        );
        assert_eq!(
            pin(&JoinReply::Approved {
                admit: device.clone(),
                owner: device_of(&ann),
                room_name: "Room".into()
            }),
            "211 8b35957628efd9f2e9010bcf0c2b0f9275167e4c1e6af97502d67d5470306e9a"
        );

        // The link protocol.
        let state = LinkMsg::State(ProfileState {
            name: Some(("Ann".into(), 5)),
            rooms: vec![(id, true, 6), (RoomId::from_key(ben.public()), false, 7)],
            devices: vec![device_of(&ann), device_of(&phone)],
            keys: vec![(id, SecretBytes(room.to_bytes()))],
            requests: vec![(
                id,
                vec![
                    JoinAsk {
                        requester: device_of(&ben),
                        person: person(&ben),
                        name: "Ben".into(),
                        ts: 8,
                    },
                    JoinAsk {
                        requester: device_of(&phone),
                        person: person(&ann),
                        name: "Ann".into(),
                        ts: 9,
                    },
                ],
            )],
            gates: vec![(id, Some([3; 8]), true)],
            declined: vec![(id, 10, vec![(Asker::from_key(ben.public()), 11)])],
            hosting: vec![id],
            logs: vec![(id, 4, [5; 32])],
            old: false,
        });
        assert_eq!(
            pin(&state),
            "588 fb23be6ebf475e9b2fa6d710dc1478641b51177bac21b626a98ce42c45180dd6"
        );
        assert_eq!(
            pin(&LinkMsg::Hello { cert: Some(cert) }),
            "130 7f20a475d86e03f9458f861bfdfbdb1df65f53d7701515503f1e3cc2588b2142"
        );
        let cmd = |cmd| {
            pin(&LinkMsg::Do {
                id: 3,
                room: id,
                cmd,
            })
        };
        assert_eq!(
            cmd(OwnerCmd::Approve {
                requester: device_of(&ben)
            }),
            "67 f5e47a5cbbbf167d59da11a893beac32bca89584a49a474c6cf3a794844a9662"
        );
        assert_eq!(
            cmd(OwnerCmd::Deny {
                requester: device_of(&ben)
            }),
            "67 eabd7e0e425be9597cb597a6f940da0272c763b009fbe14e62329b4ab16acd68"
        );
        assert_eq!(
            cmd(OwnerCmd::Remove {
                member: person(&ann),
                purge: true
            }),
            "68 d685d21184992e4dd54b091cfd30b33a13d9f7852779deddbbf070fa9266ffda"
        );
        assert_eq!(
            cmd(OwnerCmd::Channel {
                kind: ChannelKind::Voice,
                name: "Talk".into()
            }),
            "41 b7c0e042b21314a792f913bf925aed48a3edd621f76ef0ae39256452f1ec5143"
        );
        assert_eq!(
            cmd(OwnerCmd::Heal {
                a: admit.clone(),
                b: remove.clone()
            }),
            "314 166ac15f81c5b1bb86efe04e539a7599bd2f7acd709863017c2084b0af465196"
        );
        assert_eq!(
            pin(&LinkMsg::RoomLog {
                room: id,
                events: vec![meta, admit]
            }),
            "317 3f2c3fddd322078833d6f58a5f0f0e44b4cea39019e91d72c0f699660f058922"
        );

        // And where an ID is written out as text: in the names of settings kept per room.
        assert_eq!(
            keys::invite(&id),
            "invite:8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c"
        );
        assert_eq!(
            keys::room_key(&id),
            "roomkey:8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c"
        );

        // And what the interface is given for a message: who wrote it, and its ID.
        let message = crate::state::Message {
            author: author(&phone),
            seq: 1,
            channel: 7,
            person: person(&ann),
            ts: 5,
            kind: crate::state::MessageKind::Text,
            text: "hello".into(),
            image: None,
        };
        assert_eq!(
            serde_json::to_string(&crate::view::MessageView::new(&message, None)).unwrap(),
            r#"{"id":"ed4928c628d1c2c6eae90338905995612959273a5c63f93636c14614ac8737d1:1","channel":7,"author":"8139770ea87d175f56a35466c34c7ecccb8d8a91b4ee37a25df60f5b8fc9b394","ts":5,"kind":"text","text":"hello","image":null}"#
        );
    }
}
