//! What MTA (互传联盟, the Mutual Transmission Alliance of Xiaomi, OPPO,
//! vivo and others) puts on the air and on the wire.
//!
//! Written from CatShare (`kmod-midori/CatShare`, MIT), the open Android
//! implementation; `est/mtapy` (GPL-3.0) was read for comparison. See
//! `docs/INTEROP.md` section 6.4.
//!
//! * Bluetooth LE: the receiver advertises [`ADV_SERVICE_UUID`] with two
//!   service data entries (see [`Advert`]) and runs a GATT service
//!   [`SERVICE_UUID`] with a readable [`CHAR_STATUS_UUID`] (a [`DeviceInfo`]
//!   with its ephemeral public key) and a writable [`CHAR_P2P_UUID`] where
//!   the sender writes a [`P2pInfo`]: the Wi-Fi Direct group it opened and
//!   the port of its HTTPS server, encrypted with the [`SessionCipher`].
//! * The receiver joins the group, connects to `wss://<owner>:<port>/websocket`
//!   and exchanges [`WsMessage`]s, then downloads one ZIP from
//!   `/download?taskId=…`.

use aes::Aes256;
use aes::cipher::generic_array::GenericArray;
use aes::cipher::{BlockEncrypt, KeyInit};
use data_encoding::BASE64;
use ring::agreement;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{Error, Result};

/// Advertised by a device that can receive.
pub const ADV_SERVICE_UUID: &str = "00003331-0000-1000-8000-008123456789";
pub const SERVICE_UUID: &str = "00009955-0000-1000-8000-00805f9b34fb";
/// Read: the receiver's [`DeviceInfo`].
pub const CHAR_STATUS_UUID: &str = "00009954-0000-1000-8000-00805f9b34fb";
/// Written: the sender's [`P2pInfo`].
pub const CHAR_P2P_UUID: &str = "00009953-0000-1000-8000-00805f9b34fb";
/// 16-bit service data UUID whose 6-byte value carries capability flags,
/// as advertised with 5 GHz support and no brand. The UUID itself carries
/// both: `0000<5 GHz><brand>-…`, see [`Advert::flags_uuid`].
pub const FLAGS_DATA_UUID: &str = "000001ff-0000-1000-8000-00805f9b34fb";
/// 16-bit service data UUID whose 27-byte value carries the name.
pub const NAME_DATA_UUID: &str = "0000ffff-0000-1000-8000-00805f9b34fb";

/// The only protocol version anyone speaks.
pub const PROTOCOL_VERSION: i64 = 1;

pub const STATUS_OK: i64 = 1;
pub const STATUS_ERROR: i64 = 2;
pub const STATUS_REFUSED: i64 = 3;
/// The reason that goes with [`STATUS_REFUSED`] when the user said no.
pub const REASON_REFUSED: &str = "user refuse";

// ------------------------------------------------------------------ GATT

/// The receiver's status characteristic.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub state: i64,
    /// Ephemeral P-256 public key, base64 of the X.509 SubjectPublicKeyInfo.
    /// Without it the [`P2pInfo`] travels in clear.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub mac: String,
    #[serde(rename = "catShare", default, skip_serializing_if = "Option::is_none")]
    pub cat_share: Option<i64>,
}

/// What the sender writes: its Wi-Fi Direct group and HTTPS port. `ssid`,
/// `psk` and `mac` are encrypted when `key` is set.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct P2pInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub ssid: String,
    pub psk: String,
    pub mac: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(rename = "catShare", default, skip_serializing_if = "Option::is_none")]
    pub cat_share: Option<i64>,
}

/// A MAC address for when the real one is not known (Android shows this
/// one to apps, too).
pub const PLACEHOLDER_MAC: &str = "02:00:00:00:00:00";

// ---------------------------------------------------------------- crypto

/// DER prefix of a P-256 SubjectPublicKeyInfo holding an uncompressed point.
const P256_SPKI_PREFIX: [u8; 26] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
    0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];

/// One side's ephemeral key for the exchange over GATT. Used once.
pub struct EphemeralKey {
    private: agreement::EphemeralPrivateKey,
    public: String,
}

impl EphemeralKey {
    pub fn generate() -> Result<Self> {
        let rng = ring::rand::SystemRandom::new();
        let private = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng)
            .map_err(|_| Error::Protocol("cannot generate a P-256 key".into()))?;
        let point = private
            .compute_public_key()
            .map_err(|_| Error::Protocol("cannot compute a P-256 public key".into()))?;
        let mut spki = P256_SPKI_PREFIX.to_vec();
        spki.extend_from_slice(point.as_ref());
        Ok(Self {
            private,
            public: BASE64.encode(&spki),
        })
    }

    /// Base64 SubjectPublicKeyInfo, as it goes into `key`.
    pub fn public(&self) -> &str {
        &self.public
    }

    /// Agree with the peer's `key` on the [`SessionCipher`].
    pub fn agree(self, peer: &str) -> Result<SessionCipher> {
        let spki = BASE64
            .decode(peer.trim().as_bytes())
            .map_err(|_| Error::Protocol("peer key is not base64".into()))?;
        let point = spki
            .strip_prefix(&P256_SPKI_PREFIX[..])
            .filter(|p| p.len() == 65)
            .ok_or_else(|| Error::Protocol("peer key is not an uncompressed P-256 key".into()))?;
        let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, point);
        agreement::agree_ephemeral(self.private, &peer, |secret| {
            let mut key = [0u8; 32];
            key.copy_from_slice(secret);
            SessionCipher { key }
        })
        .map_err(|_| Error::Protocol("key agreement failed".into()))
    }
}

/// AES-256-CTR with the raw ECDH secret as key and the fixed IV
/// `"0102030405060708"` (as ASCII), as `AES/CTR/NoPadding` in Java. The IV
/// never changes, so this only hides the group's credentials from someone
/// who did not take part in the exchange; it proves nothing about either
/// side (security level D).
#[derive(Clone)]
pub struct SessionCipher {
    key: [u8; 32],
}

const IV: &[u8; 16] = b"0102030405060708";

impl SessionCipher {
    fn apply(&self, data: &mut [u8]) {
        let cipher = Aes256::new(GenericArray::from_slice(&self.key));
        let mut counter = u128::from_be_bytes(*IV);
        for chunk in data.chunks_mut(16) {
            let mut block = GenericArray::from(counter.to_be_bytes());
            cipher.encrypt_block(&mut block);
            for (byte, k) in chunk.iter_mut().zip(block.iter()) {
                *byte ^= k;
            }
            counter = counter.wrapping_add(1);
        }
    }

    pub fn encrypt(&self, text: &str) -> String {
        let mut data = text.as_bytes().to_vec();
        self.apply(&mut data);
        BASE64.encode(&data)
    }

    pub fn decrypt(&self, encoded: &str) -> Result<String> {
        let mut data = BASE64
            .decode(encoded.trim().as_bytes())
            .map_err(|_| Error::Protocol("encrypted field is not base64".into()))?;
        self.apply(&mut data);
        String::from_utf8(data).map_err(|_| Error::Protocol("decrypted field is not text".into()))
    }
}

// ------------------------------------------------------------ advertising

/// The receiver's advertisement, as CatShare reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Advert {
    /// Two random bytes as four hex digits; stable while the app runs.
    pub sender_id: String,
    /// At most 15 bytes of UTF-8; a cut name ends in `…`.
    pub name: String,
    /// Brand code, see [`brand_name`].
    pub brand: Option<u8>,
    pub supports_5ghz: bool,
}

impl Advert {
    /// Read the advertisement from its service data entries
    /// (`(uuid, value)`, UUIDs in lower case).
    pub fn parse<'a>(service_data: impl IntoIterator<Item = (&'a str, &'a [u8])>) -> Option<Self> {
        let mut name = None;
        let mut sender_id = None;
        let mut brand = None;
        let mut supports_5ghz = false;
        for (uuid, data) in service_data {
            match data.len() {
                6 => {
                    let hex = uuid.get(..8)?;
                    let bytes = data_encoding::HEXLOWER_PERMISSIVE
                        .decode(hex.as_bytes())
                        .ok()?;
                    supports_5ghz = bytes[2] == 1;
                    brand = Some(bytes[3]).filter(|b| *b != 0xff);
                }
                27 => {
                    sender_id = Some(format!("{:02x}{:02x}", data[8], data[9]));
                    let raw: Vec<u8> = data[10..26]
                        .iter()
                        .copied()
                        .take_while(|b| *b != 0)
                        .collect();
                    let mut text = String::from_utf8_lossy(&raw).into_owned();
                    if text.ends_with('\t') {
                        text.pop();
                        text.push('…');
                    }
                    name = Some(text);
                }
                _ => {}
            }
        }
        Some(Self {
            sender_id: sender_id?,
            name: name?,
            brand,
            supports_5ghz,
        })
    }

    /// The two service data entries to advertise: flags (advertising data)
    /// and name (scan response).
    /// The flags entry's UUID: `0000`, then 5 GHz support and the brand
    /// code (`ff` for none) as two hex bytes, on the Bluetooth base.
    pub fn flags_uuid(&self) -> String {
        format!(
            "0000{:02x}{:02x}-0000-1000-8000-00805f9b34fb",
            u8::from(self.supports_5ghz),
            self.brand.unwrap_or(0xff)
        )
    }

    pub fn service_data(&self) -> [(String, Vec<u8>); 2] {
        let id = u16::from_str_radix(&self.sender_id, 16)
            .unwrap_or(0)
            .to_be_bytes();
        let mut flags = vec![0u8; 6];
        flags[..2].copy_from_slice(&id);
        let mut named = vec![0u8; 27];
        named[8..10].copy_from_slice(&id);
        let name = short_name(&self.name);
        named[10..10 + name.len()].copy_from_slice(&name);
        named[26] = 1;
        [
            (self.flags_uuid(), flags),
            (NAME_DATA_UUID.to_owned(), named),
        ]
    }
}

/// The name as it fits in the advertisement: whole if at most 15 bytes,
/// otherwise cut at a character boundary and marked with a tab.
fn short_name(name: &str) -> Vec<u8> {
    if name.len() <= 15 {
        return name.as_bytes().to_vec();
    }
    let mut end = 15;
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    let mut cut = name.as_bytes()[..end].to_vec();
    cut.push(b'\t');
    cut
}

/// The maker behind a brand code (CatShare's table).
pub fn brand_name(code: u8) -> Option<&'static str> {
    Some(match code {
        11 => "realme",
        10..=19 => "OPPO",
        20..=29 => "vivo",
        30..=39 => "Xiaomi",
        41..=45 => "OnePlus",
        50..=59 => "Meizu",
        70..=75 => "Samsung",
        100..=109 => "Lenovo",
        _ => return None,
    })
}

// -------------------------------------------------------------- websocket

/// One WebSocket text message: `type:id:name` or `type:id:name?{json}`.
#[derive(Clone, Debug, PartialEq)]
pub struct WsMessage {
    /// `action` or `ack`.
    pub kind: String,
    pub id: i64,
    pub name: String,
    pub payload: Option<Map<String, Value>>,
}

impl WsMessage {
    pub fn action(id: i64, name: &str, payload: Option<Map<String, Value>>) -> Self {
        Self {
            kind: "action".into(),
            id,
            name: name.into(),
            payload,
        }
    }

    pub fn ack(&self, payload: Option<Map<String, Value>>) -> Self {
        Self {
            kind: "ack".into(),
            id: self.id,
            name: self.name.clone(),
            payload,
        }
    }

    pub fn is_action(&self, name: &str) -> bool {
        self.kind == "action" && self.name.eq_ignore_ascii_case(name)
    }

    pub fn is_ack(&self, name: &str) -> bool {
        self.kind == "ack" && self.name.eq_ignore_ascii_case(name)
    }

    pub fn parse(text: &str) -> Option<Self> {
        let (head, json) = match text.split_once('?') {
            Some((head, json)) => (head, Some(json)),
            None => (text, None),
        };
        let mut parts = head.splitn(3, ':');
        let kind = parts.next()?;
        let id = parts.next()?;
        let name = parts.next()?;
        let word =
            |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !word(kind) || !word(name) || id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let payload = match json.filter(|j| !j.is_empty()) {
            Some(json) => match serde_json::from_str(json).ok()? {
                Value::Object(map) => Some(map),
                _ => return None,
            },
            None => None,
        };
        Some(Self {
            kind: kind.into(),
            id: id.parse().ok()?,
            name: name.into(),
            payload,
        })
    }

    pub fn text(&self) -> String {
        let mut out = format!("{}:{}:{}", self.kind, self.id, self.name);
        if let Some(payload) = &self.payload {
            out.push('?');
            out.push_str(&Value::Object(payload.clone()).to_string());
        }
        out
    }

    /// A string field, also accepting a number (task ids are both).
    pub fn field(&self, key: &str) -> Option<String> {
        match self.payload.as_ref()?.get(key)? {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        }
    }

    pub fn number(&self, key: &str) -> Option<i64> {
        match self.payload.as_ref()?.get(key)? {
            Value::Number(n) => n.as_i64(),
            Value::String(s) => s.parse().ok(),
            _ => None,
        }
    }
}

pub fn object(pairs: impl IntoIterator<Item = (&'static str, Value)>) -> Map<String, Value> {
    pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
}

pub fn version_negotiation(id: i64) -> WsMessage {
    WsMessage::action(
        id,
        "versionNegotiation",
        Some(object([
            ("version", PROTOCOL_VERSION.into()),
            ("versions", vec![PROTOCOL_VERSION].into()),
        ])),
    )
}

pub fn status(id: i64, task_id: &str, kind: i64, reason: &str) -> WsMessage {
    WsMessage::action(
        id,
        "status",
        Some(object([
            ("taskId", task_id.into()),
            ("id", task_id.into()),
            ("type", kind.into()),
            ("reason", reason.into()),
        ])),
    )
}

/// The offer, `sendRequest`'s payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SendRequest {
    pub task_id: String,
    pub sender_id: String,
    pub sender_name: String,
    /// Name of the first file.
    pub file_name: String,
    pub mime_type: String,
    pub file_count: u64,
    pub total_size: u64,
    /// CatShare's extension: a text instead of files.
    pub text: Option<String>,
    /// Path of a thumbnail on the sender's server.
    pub thumbnail: Option<String>,
}

impl SendRequest {
    pub fn message(&self, id: i64) -> WsMessage {
        let mut map = object([
            ("taskId", self.task_id.clone().into()),
            ("id", self.task_id.clone().into()),
            ("senderId", self.sender_id.clone().into()),
            ("senderName", self.sender_name.clone().into()),
            ("fileName", self.file_name.clone().into()),
            ("mimeType", self.mime_type.clone().into()),
            ("fileCount", self.file_count.into()),
            ("totalSize", self.total_size.into()),
        ]);
        if let Some(text) = &self.text {
            map.insert("catShareText".into(), text.clone().into());
        }
        if let Some(path) = &self.thumbnail {
            map.insert("thumbnail".into(), path.clone().into());
        }
        WsMessage::action(id, "sendRequest", Some(map))
    }

    pub fn from_message(message: &WsMessage) -> Option<Self> {
        let count = |key| message.number(key).and_then(|n| u64::try_from(n).ok());
        Some(Self {
            task_id: message.field("taskId").or_else(|| message.field("id"))?,
            sender_id: message.field("senderId").unwrap_or_default(),
            sender_name: message
                .field("senderName")
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| "?".into()),
            file_name: message.field("fileName").unwrap_or_default(),
            mime_type: message.field("mimeType").unwrap_or_else(|| "*/*".into()),
            file_count: count("fileCount").unwrap_or(1).max(1),
            total_size: count("totalSize").unwrap_or(0),
            text: message.field("catShareText"),
            thumbnail: message.field("thumbnail").filter(|p| p.starts_with('/')),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip_like_catshare() {
        let m = WsMessage::parse("action:0:versionNegotiation?{\"version\":1,\"versions\":[1]}")
            .unwrap();
        assert!(m.is_action("versionnegotiation"));
        assert_eq!(m.number("version"), Some(1));
        assert_eq!(WsMessage::parse(&m.text()), Some(m.clone()));
        assert_eq!(m.ack(None).text(), "ack:0:versionNegotiation");
        assert!(WsMessage::parse("ack:x:status").is_none());
        assert!(WsMessage::parse("action:1:status?[1]").is_none());
        let st = status(99, "42", STATUS_REFUSED, REASON_REFUSED);
        assert_eq!(
            WsMessage::parse(&st.text())
                .unwrap()
                .field("taskId")
                .unwrap(),
            "42"
        );
    }

    #[test]
    fn send_request_survives_the_wire() {
        let request = SendRequest {
            task_id: "123456".into(),
            sender_id: "ab12".into(),
            sender_name: "Desk".into(),
            file_name: "a.jpg".into(),
            mime_type: "image/jpeg".into(),
            file_count: 2,
            total_size: 300,
            text: None,
            thumbnail: Some("/thumbnail".into()),
        };
        let back = WsMessage::parse(&request.message(1).text()).unwrap();
        assert_eq!(SendRequest::from_message(&back), Some(request));
    }

    #[test]
    fn both_sides_derive_the_same_cipher() {
        let a = EphemeralKey::generate().unwrap();
        let b = EphemeralKey::generate().unwrap();
        let (a_pub, b_pub) = (a.public().to_owned(), b.public().to_owned());
        assert!(
            BASE64
                .decode(a_pub.as_bytes())
                .unwrap()
                .starts_with(&P256_SPKI_PREFIX)
        );
        let ca = a.agree(&b_pub).unwrap();
        let cb = b.agree(&a_pub).unwrap();
        let sealed = ca.encrypt("DIRECT-ab12CD34 with a longer tail than one block");
        assert_eq!(
            cb.decrypt(&sealed).unwrap(),
            "DIRECT-ab12CD34 with a longer tail than one block"
        );
        assert!(EphemeralKey::generate().unwrap().agree("AAAA").is_err());
    }

    #[test]
    fn ctr_matches_the_reference_vector() {
        // NIST SP 800-38A F.5.5 (CTR-AES256), with its key and counter.
        let key: [u8; 32] = data_encoding::HEXLOWER
            .decode(b"603deb1015ca71be2b73aef0857d77811f352c073b6108d72d9810a30914dff4")
            .unwrap()
            .try_into()
            .unwrap();
        let cipher = SessionCipher { key };
        // Our IV is fixed, so check the block function against the vector's
        // first block by running CTR from its counter by hand.
        let aes = Aes256::new(GenericArray::from_slice(&key));
        let counter: [u8; 16] = data_encoding::HEXLOWER
            .decode(b"f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff")
            .unwrap()
            .try_into()
            .unwrap();
        let mut block = GenericArray::from(counter);
        aes.encrypt_block(&mut block);
        let plain = data_encoding::HEXLOWER
            .decode(b"6bc1bee22e409f96e93d7e117393172a")
            .unwrap();
        let out: Vec<u8> = plain.iter().zip(block.iter()).map(|(p, k)| p ^ k).collect();
        assert_eq!(
            data_encoding::HEXLOWER.encode(&out),
            "601ec313775789a5b7a7f504bbf3d228"
        );
        // And encryption is its own inverse.
        let mut data = b"0123456789abcdefXYZ".to_vec();
        cipher.apply(&mut data);
        cipher.apply(&mut data);
        assert_eq!(data, b"0123456789abcdefXYZ");
    }

    #[test]
    fn adverts_round_trip_and_cut_names() {
        let advert = Advert {
            sender_id: "0a1b".into(),
            name: "小米 14 Ultra 的手机".into(),
            brand: None,
            supports_5ghz: false,
        };
        let data = advert.service_data();
        let parsed = Advert::parse(data.iter().map(|(u, d)| (u.as_str(), d.as_slice()))).unwrap();
        assert_eq!(parsed.sender_id, "0a1b");
        assert!(!parsed.supports_5ghz);
        assert_eq!(parsed.brand, None);
        let realme = Advert {
            brand: Some(11),
            supports_5ghz: true,
            ..advert.clone()
        };
        let data = realme.service_data();
        let parsed = Advert::parse(data.iter().map(|(u, d)| (u.as_str(), d.as_slice()))).unwrap();
        assert_eq!((parsed.brand, parsed.supports_5ghz), (Some(11), true));
        assert!(parsed.name.ends_with('…'));
        assert!(parsed.name.starts_with("小米 14 Ultra"));
        let flags = [("0000010b-0000-1000-8000-00805f9b34fb", &[0u8; 6][..])];
        let named = data[1].1.clone();
        let p = Advert::parse(
            flags
                .into_iter()
                .chain([(NAME_DATA_UUID, named.as_slice())]),
        )
        .unwrap();
        assert_eq!(p.brand.and_then(brand_name), Some("realme"));
        assert!(p.supports_5ghz);
        assert_eq!(brand_name(12), Some("OPPO"));
    }
}
