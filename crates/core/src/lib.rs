//! Tincan core: private group chat between friends, peer to peer over iroh.
//!
//! A chatroom is a keypair. Its public key is the invite code and the root of trust: the
//! owner, who holds the secret key, signs an admission for each member, and members only talk
//! to peers who can show one. Everything in a room is an event signed by its author, and
//! members keep each other's logs in sync over direct connections.

mod api;
mod error;
mod event;
mod ids;
mod image;
mod node;
mod session;
mod settings;
mod state;
mod store;
mod view;
mod wire;

pub use api::{dispatch, ApiError, Command};
pub use error::Code;
pub use event::ChannelKind;
pub use ids::{
    parse_device, parse_hash, parse_person, parse_room, BlobHash, ChannelId, DeviceId, PersonId,
    RoomId,
};
pub use iroh::address_lookup::MemoryLookup;
pub use iroh::PublicKey;
pub use node::{
    locked, Config, LinkOffer, NetMode, Node, Picture, StreamDemand, VideoFrame, VoicePacket,
};
pub use session::{next_event, Session};
pub use settings::{Policy, Settings};
pub use state::{MessageKind, Status};
pub use view::{
    ChannelView, ImageView, JoinRequestView, MemberView, MessageView, MyVoiceView, ProfileView,
    RoomView, StateView, UiEvent, VoiceParticipant,
};
