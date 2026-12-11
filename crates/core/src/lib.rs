//! Tincan core: private group chat between friends, peer to peer over iroh.
//!
//! A chatroom is a keypair. Its public key is the invite code and the root of trust: the
//! owner, who holds the secret key, signs an admission for each member, and members only talk
//! to peers who can show one. Everything in a room is an event signed by its author, and
//! members keep each other's logs in sync over direct connections.

mod api;
mod node;
mod state;
mod store;
mod types;

pub use api::dispatch;
pub use iroh::address_lookup::MemoryLookup;
pub use iroh::PublicKey;
pub use node::{locked, Config, NetMode, Node, StreamDemand, VideoFrame, VoicePacket};
pub use types::{
    ChannelId, ChannelKind, ChannelView, ImageView, JoinRequestView, MemberView, MessageView, MyVoiceView,
    Policy, ProfileView, RoomView, Settings, StateView, UiEvent, VoiceParticipant,
};
