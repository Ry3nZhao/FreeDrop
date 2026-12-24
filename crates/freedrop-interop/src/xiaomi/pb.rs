//! The protobuf messages of Xiaomi's Lyra link, written out by hand for
//! prost from HyperClix's `auth.proto` and `lyra.proto` (MIT). Only what
//! file sharing needs is declared; prost skips the rest.

#![allow(clippy::derive_partial_eq_without_eq, dead_code)]

use prost::Message;

// ---- auth.proto ----

#[derive(Clone, PartialEq, Message)]
pub struct KeyPoint {
    #[prost(uint64, optional, tag = "1")]
    pub kind: Option<u64>,
    #[prost(bytes = "vec", optional, tag = "2")]
    pub data: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
pub struct EncryptionSuite {
    #[prost(uint64, optional, tag = "1")]
    pub id: Option<u64>,
    #[prost(bytes = "vec", optional, tag = "2")]
    pub nonce: Option<Vec<u8>>,
    #[prost(uint64, optional, tag = "3")]
    pub capability: Option<u64>,
    #[prost(uint64, optional, tag = "4")]
    pub cipher: Option<u64>,
    #[prost(message, optional, tag = "5")]
    pub point: Option<KeyPoint>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Credential {
    #[prost(bytes = "vec", optional, tag = "1")]
    pub certificate: Option<Vec<u8>>,
    #[prost(bytes = "vec", optional, tag = "2")]
    pub signature: Option<Vec<u8>>,
}

#[derive(Clone, Copy, PartialEq, Message)]
pub struct AuthFlag {
    #[prost(uint64, optional, tag = "1")]
    pub enabled: Option<u64>,
}

#[derive(Clone, PartialEq, Message)]
pub struct PairClientNotify {
    #[prost(message, optional, tag = "1")]
    pub suite: Option<EncryptionSuite>,
    #[prost(message, optional, tag = "2")]
    pub flag2: Option<AuthFlag>,
    #[prost(message, optional, tag = "3")]
    pub flag3: Option<AuthFlag>,
}

#[derive(Clone, PartialEq, Message)]
pub struct PairServerNotify {
    #[prost(message, optional, tag = "1")]
    pub suite: Option<EncryptionSuite>,
    #[prost(bytes = "vec", optional, tag = "2")]
    pub encrypted_credential: Option<Vec<u8>>,
    #[prost(message, optional, tag = "3")]
    pub flag3: Option<AuthFlag>,
    #[prost(message, optional, tag = "4")]
    pub flag4: Option<AuthFlag>,
}

#[derive(Clone, PartialEq, Message)]
pub struct PairClientFinished {
    #[prost(bytes = "vec", optional, tag = "1")]
    pub encrypted_credential: Option<Vec<u8>>,
    #[prost(bytes = "vec", optional, tag = "2")]
    pub encrypted_private_data: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
pub struct PairServerFinished {
    #[prost(bytes = "vec", optional, tag = "1")]
    pub encrypted_proof: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
pub struct PairAuthMessage {
    #[prost(uint64, optional, tag = "1")]
    pub kind: Option<u64>,
    #[prost(message, optional, tag = "2")]
    pub notify: Option<PairClientNotify>,
    #[prost(message, optional, tag = "3")]
    pub reply: Option<PairServerNotify>,
    #[prost(message, optional, tag = "4")]
    pub finished: Option<PairClientFinished>,
    #[prost(message, optional, tag = "5")]
    pub proof: Option<PairServerFinished>,
}

#[derive(Clone, PartialEq, Message)]
pub struct CertificateNotify {
    #[prost(message, optional, tag = "1")]
    pub suite: Option<EncryptionSuite>,
    #[prost(uint64, optional, tag = "2")]
    pub marker: Option<u64>,
}

#[derive(Clone, PartialEq, Message)]
pub struct CertificateReply {
    #[prost(message, optional, tag = "1")]
    pub suite: Option<EncryptionSuite>,
    #[prost(bytes = "vec", optional, tag = "2")]
    pub encrypted_signature: Option<Vec<u8>>,
    #[prost(message, optional, tag = "4")]
    pub flag4: Option<AuthFlag>,
    #[prost(message, optional, tag = "5")]
    pub flag5: Option<AuthFlag>,
}

#[derive(Clone, PartialEq, Message)]
pub struct CertificateFinished {
    #[prost(bytes = "vec", optional, tag = "1")]
    pub encrypted_signature: Option<Vec<u8>>,
    #[prost(bytes = "vec", optional, tag = "2")]
    pub private_data: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
pub struct CertificateProof {
    #[prost(bytes = "vec", optional, tag = "1")]
    pub encrypted_proof: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
pub struct CertificateAuthMessage {
    #[prost(uint64, optional, tag = "1")]
    pub kind: Option<u64>,
    #[prost(message, optional, tag = "2")]
    pub notify: Option<CertificateNotify>,
    #[prost(message, optional, tag = "3")]
    pub reply: Option<CertificateReply>,
    #[prost(message, optional, tag = "4")]
    pub finished: Option<CertificateFinished>,
    #[prost(message, optional, tag = "5")]
    pub proof: Option<CertificateProof>,
}

#[derive(Clone, PartialEq, Message)]
pub struct AuthEnvelope {
    #[prost(uint64, optional, tag = "1")]
    pub family: Option<u64>,
    #[prost(uint64, optional, tag = "2")]
    pub subkind: Option<u64>,
    #[prost(message, optional, tag = "6")]
    pub pair: Option<PairAuthMessage>,
    #[prost(message, optional, tag = "7")]
    pub certificate: Option<CertificateAuthMessage>,
}

// ---- lyra.proto: devices ----

#[derive(Clone, Copy, PartialEq, Message)]
pub struct WifiCapabilities {
    #[prost(fixed32, optional, tag = "1")]
    pub flags: Option<u32>,
}

#[derive(Clone, PartialEq, Message)]
pub struct PhysicalDevice {
    #[prost(bytes = "vec", optional, tag = "2")]
    pub short_id: Option<Vec<u8>>,
    #[prost(uint64, optional, tag = "3")]
    pub version: Option<u64>,
    #[prost(bytes = "vec", optional, tag = "4")]
    pub account_id: Option<Vec<u8>>,
    #[prost(uint64, optional, tag = "5")]
    pub device_type: Option<u64>,
    #[prost(string, optional, tag = "6")]
    pub name: Option<String>,
    #[prost(uint64, optional, tag = "9")]
    pub supported_medium: Option<u64>,
    #[prost(bytes = "vec", optional, tag = "10")]
    pub wifi_proto: Option<Vec<u8>>,
}

// ---- lyra.proto: physical frames ----

#[derive(Clone, PartialEq, Message)]
pub struct PhysicalSync {
    #[prost(uint64, optional, tag = "1")]
    pub timestamp: Option<u64>,
    #[prost(message, optional, tag = "2")]
    pub device: Option<PhysicalDevice>,
    #[prost(uint64, optional, tag = "3")]
    pub medium: Option<u64>,
    #[prost(bytes = "vec", optional, tag = "4")]
    pub quick_connect: Option<Vec<u8>>,
    #[prost(uint64, optional, tag = "5")]
    pub medium_dup: Option<u64>,
}

#[derive(Clone, PartialEq, Message)]
pub struct PhysicalSyncReply {
    #[prost(uint64, optional, tag = "1")]
    pub timestamp: Option<u64>,
    #[prost(message, optional, tag = "2")]
    pub device: Option<PhysicalDevice>,
    #[prost(uint64, optional, tag = "3")]
    pub medium: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Message)]
pub struct PhysicalHeartbeat {
    #[prost(uint64, optional, tag = "1")]
    pub uptime_ms: Option<u64>,
    #[prost(uint64, optional, tag = "2")]
    pub status: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Message)]
pub struct PhysicalHeartbeatAck {
    #[prost(uint64, optional, tag = "1")]
    pub uptime_ms: Option<u64>,
    #[prost(uint64, optional, tag = "2")]
    pub request_status: Option<u64>,
    #[prost(uint64, optional, tag = "3")]
    pub request_uptime_ms: Option<u64>,
    #[prost(uint64, optional, tag = "4")]
    pub request_field4: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Message)]
pub struct PhysicalClose {
    #[prost(uint64, optional, tag = "1")]
    pub timestamp: Option<u64>,
}

#[derive(Clone, PartialEq, Message)]
pub struct PhysicalFrameInner {
    #[prost(uint64, optional, tag = "1")]
    pub id: Option<u64>,
    #[prost(uint64, optional, tag = "2")]
    pub kind: Option<u64>,
    #[prost(message, optional, tag = "3")]
    pub sync_request: Option<PhysicalSync>,
    #[prost(message, optional, tag = "4")]
    pub sync_reply: Option<PhysicalSyncReply>,
    #[prost(message, optional, tag = "6")]
    pub heartbeat: Option<PhysicalHeartbeat>,
    #[prost(message, optional, tag = "7")]
    pub heartbeat_ack: Option<PhysicalHeartbeatAck>,
    #[prost(message, optional, tag = "8")]
    pub close: Option<PhysicalClose>,
    #[prost(message, optional, tag = "9")]
    pub close_ack: Option<PhysicalClose>,
}

#[derive(Clone, PartialEq, Message)]
pub struct PhysicalEnvelope {
    #[prost(message, optional, tag = "2")]
    pub frame: Option<PhysicalFrameInner>,
}

#[derive(Clone, PartialEq, Message)]
pub struct PhysicalOuter {
    #[prost(message, optional, tag = "2")]
    pub envelope: Option<PhysicalEnvelope>,
}

// ---- lyra.proto: logical frames ----

#[derive(Clone, PartialEq, Message)]
pub struct UidFeature {
    #[prost(bytes = "vec", optional, tag = "1")]
    pub nonce: Option<Vec<u8>>,
    #[prost(bytes = "vec", optional, tag = "2")]
    pub digest: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
pub struct LogicalSync {
    #[prost(uint64, optional, tag = "1")]
    pub timeout_ms: Option<u64>,
    #[prost(uint32, optional, tag = "2")]
    pub trust: Option<u32>,
    #[prost(uint64, optional, tag = "3")]
    pub key_index: Option<u64>,
    #[prost(string, optional, tag = "4")]
    pub service: Option<String>,
    #[prost(bytes = "vec", optional, tag = "5")]
    pub uid_feature: Option<Vec<u8>>,
    #[prost(bytes = "vec", optional, tag = "8")]
    pub cache: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
pub struct UserInfo {
    #[prost(uint32, optional, tag = "1")]
    pub platform: Option<u32>,
    #[prost(bytes = "vec", optional, tag = "2")]
    pub package_name: Option<Vec<u8>>,
    #[prost(bytes = "vec", optional, tag = "4")]
    pub user_data: Option<Vec<u8>>,
    #[prost(uint64, optional, tag = "6")]
    pub version: Option<u64>,
    #[prost(bytes = "vec", optional, tag = "10")]
    pub quick_peer_port: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
pub struct ServiceRequest {
    #[prost(uint64, optional, tag = "1")]
    pub version: Option<u64>,
    #[prost(string, optional, tag = "2")]
    pub service: Option<String>,
    #[prost(bytes = "vec", optional, tag = "3")]
    pub user_data: Option<Vec<u8>>,
    #[prost(uint32, optional, tag = "4")]
    pub trust: Option<u32>,
    #[prost(uint64, optional, tag = "5")]
    pub timeout_ms: Option<u64>,
    #[prost(uint64, optional, tag = "6")]
    pub medium: Option<u64>,
    #[prost(uint64, optional, tag = "7")]
    pub flag: Option<u64>,
}

#[derive(Clone, PartialEq, Message)]
pub struct ServiceResponse {
    #[prost(uint64, optional, tag = "1")]
    pub status: Option<u64>,
    #[prost(bytes = "vec", optional, tag = "2")]
    pub user_data: Option<Vec<u8>>,
    #[prost(uint64, optional, tag = "3")]
    pub version: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Message)]
pub struct LogicalAckOptions {
    #[prost(uint32, optional, tag = "1")]
    pub tunnel_proxy_port: Option<u32>,
}

#[derive(Clone, PartialEq, Message)]
pub struct LogicalAck {
    #[prost(uint32, optional, tag = "1")]
    pub status_code: Option<u32>,
    #[prost(bytes = "vec", optional, tag = "2")]
    pub user_data: Option<Vec<u8>>,
    #[prost(message, optional, tag = "3")]
    pub options: Option<LogicalAckOptions>,
}

#[derive(Clone, Copy, PartialEq, Message)]
pub struct LogicalClose {
    #[prost(uint64, optional, tag = "1")]
    pub reason: Option<u64>,
}

#[derive(Clone, PartialEq, Message)]
pub struct AuthExchange {
    #[prost(uint64, optional, tag = "1")]
    pub kind: Option<u64>,
    #[prost(bytes = "vec", optional, tag = "2")]
    pub payload: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
pub struct LogicalInner {
    #[prost(uint64, optional, tag = "1")]
    pub kind: Option<u64>,
    #[prost(message, optional, tag = "2")]
    pub service_request: Option<ServiceRequest>,
    #[prost(message, optional, tag = "3")]
    pub service_response: Option<ServiceResponse>,
    #[prost(message, optional, tag = "4")]
    pub ack: Option<LogicalAck>,
    #[prost(message, optional, tag = "5")]
    pub close: Option<LogicalClose>,
    #[prost(message, optional, tag = "6")]
    pub sync: Option<LogicalSync>,
    #[prost(message, optional, tag = "7")]
    pub auth: Option<AuthExchange>,
    #[prost(bytes = "vec", optional, tag = "8")]
    pub upgrade: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
pub struct LogicalFrameMsg {
    #[prost(uint32, optional, tag = "1")]
    pub local: Option<u32>,
    #[prost(uint32, optional, tag = "2")]
    pub remote: Option<u32>,
    #[prost(uint32, optional, tag = "3")]
    pub full: Option<u32>,
    #[prost(bool, optional, tag = "4")]
    pub encrypted: Option<bool>,
    #[prost(bytes = "vec", optional, tag = "5")]
    pub body: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
pub struct LogicalEnvelopeMsg {
    #[prost(message, optional, tag = "1")]
    pub frame: Option<LogicalFrameMsg>,
}

#[derive(Clone, PartialEq, Message)]
pub struct LogicalOuter {
    #[prost(message, optional, tag = "2")]
    pub envelope: Option<LogicalEnvelopeMsg>,
}

// ---- the mesh header around physical (1) and logical (2) frames ----

/// `kind << 3 | 1`, header length 4, total length (big endian), payload.
pub fn mesh(kind: u8, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 4);
    out.push((kind << 3) | 1);
    out.push(4);
    out.extend_from_slice(&((data.len() + 4) as u16).to_be_bytes());
    out.extend_from_slice(data);
    out
}

pub fn unmesh(data: &[u8]) -> Option<(u8, &[u8])> {
    if data.len() < 4 {
        return None;
    }
    let length = u16::from_be_bytes([data[2], data[3]]) as usize;
    let header = (data[1] & 15) as usize;
    (data.len() == length && header >= 4 && header <= length)
        .then(|| (data[0] >> 3, &data[header..]))
}

pub fn encode<M: Message>(message: &M) -> Vec<u8> {
    message.encode_to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mesh_round_trip_and_bounds() {
        let framed = mesh(2, b"hello");
        assert_eq!(framed[..4], [0x11, 4, 0, 9]);
        assert_eq!(unmesh(&framed), Some((2, &b"hello"[..])));
        assert_eq!(unmesh(&framed[..8]), None);
        assert_eq!(unmesh(&[0x11, 2, 0, 4]), None);
    }

    #[test]
    fn wifi_capabilities_are_fixed32() {
        let raw = WifiCapabilities {
            flags: Some(0x2080_0055),
        }
        .encode_to_vec();
        assert_eq!(raw[0], 0x0d);
        assert_eq!(
            u32::from_le_bytes(raw[1..5].try_into().unwrap()),
            0x2080_0055
        );
    }

    #[test]
    fn auth_flags_encode_as_in_upstream() {
        let notify = PairClientNotify {
            suite: None,
            flag2: Some(AuthFlag { enabled: Some(1) }),
            flag3: Some(AuthFlag { enabled: Some(1) }),
        };
        assert_eq!(notify.flag2.unwrap().encode_to_vec(), [8, 1]);
    }
}
