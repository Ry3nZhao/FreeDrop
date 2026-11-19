//! The "my devices" group.
//!
//! AirDrop recognises a user's own devices through their Apple ID. FreeDrop
//! has no accounts, so paired devices form a small serverless group instead.
//!
//! The group state is a set of signed statements that every member can verify
//! on its own and that can be merged in any order (a CRDT):
//!
//! * An [`AddRecord`] says "the holder of record *P* vouches for device *D*".
//!   It is signed with the device key behind *P*. Records form a tree whose
//!   root is the founder.
//! * A [`Tombstone`] kills one record. It is signed by a device that holds a
//!   record itself and lists which children of the killed record survive
//!   (`keep`), so devices the removed one vouched for earlier stay members
//!   while anything it vouches for *after* its removal is void.
//!
//! Membership is a pure function of the union of all statements, see
//! [`Group::merge`]. Tombstones always win and several tombstones for one
//! record intersect their `keep` lists, so learning more statements can only
//! ever shrink trust, never extend it to a device nobody vouched for.
//!
//! A removed device can be paired again: that creates a new record, which the
//! old tombstone does not affect.
//!
//! Next to the signed statements the group has a symmetric **secret** that is
//! only used for discovery privacy (see [`crate::beacon`]). It is replaced
//! whenever the set of killed records changes.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::id::{DeviceId, PublicKey};
use crate::identity::{self, Identity};
use crate::model::DeviceKind;
use crate::util::{random_bytes, sha256};
use crate::{Error, Result};

/// Upper bounds that keep hostile bundles cheap to process.
const MAX_RECORDS: usize = 256;
const MAX_TOMBSTONES: usize = 256;
const MAX_KEEP: usize = 256;
/// How many secrets are retained (the current one plus older ones that are
/// only used to recognise members that have not caught up yet).
const MAX_SECRETS: usize = 4;

/// Identifies a group; commits to the founder's key.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct GroupId(#[serde(with = "crate::util::bytes")] [u8; 16]);

impl fmt::Display for GroupId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&data_encoding::HEXLOWER.encode(&self.0))
    }
}

impl fmt::Debug for GroupId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "GroupId({self})")
    }
}

/// Identifies one membership record (hash of its signed content).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RecordId(#[serde(with = "crate::util::bytes")] [u8; 16]);

impl fmt::Debug for RecordId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RecordId({})", data_encoding::HEXLOWER.encode(&self.0))
    }
}

fn truncate16(digest: [u8; 32]) -> [u8; 16] {
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest[..16]);
    out
}

/// The device that created the group; the root of the record tree.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Founder {
    pub key: PublicKey,
    #[serde(with = "crate::util::bytes")]
    pub nonce: [u8; 16],
}

impl Founder {
    pub fn group_id(&self) -> GroupId {
        GroupId(truncate16(sha256(&[
            b"freedrop/group/id/v1",
            self.key.as_bytes(),
            &self.nonce,
        ])))
    }

    /// The implicit record of the founder itself.
    fn root(&self) -> RecordId {
        RecordId(truncate16(sha256(&[
            b"freedrop/group/root/v1",
            &self.group_id().0,
        ])))
    }
}

/// "The holder of `parent` vouches for `device`."
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddRecord {
    pub device: PublicKey,
    /// Record of the vouching device.
    pub parent: RecordId,
    /// Milliseconds since the Unix epoch (informational, makes re-adds unique).
    pub added_at: u64,
    /// Ed25519 signature by the device behind `parent`.
    #[serde(with = "crate::util::bytes")]
    pub sig: [u8; 64],
}

impl AddRecord {
    fn payload(&self, group: &GroupId) -> Vec<u8> {
        let mut out = Vec::with_capacity(96);
        out.extend_from_slice(b"freedrop/group/add/v1");
        out.extend_from_slice(&group.0);
        out.extend_from_slice(self.device.as_bytes());
        out.extend_from_slice(&self.parent.0);
        out.extend_from_slice(&self.added_at.to_be_bytes());
        out
    }

    pub fn id(&self, group: &GroupId) -> RecordId {
        RecordId(truncate16(sha256(&[&self.payload(group)])))
    }
}

/// "The holder of `signer` removes record `target`."
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tombstone {
    pub target: RecordId,
    /// Record of the removing device.
    pub signer: RecordId,
    pub removed_at: u64,
    /// Children of `target` that remain valid.
    #[serde(default)]
    pub keep: Vec<RecordId>,
    #[serde(with = "crate::util::bytes")]
    pub sig: [u8; 64],
}

impl Tombstone {
    fn payload(&self, group: &GroupId) -> Vec<u8> {
        let mut out = Vec::with_capacity(96 + self.keep.len() * 16);
        out.extend_from_slice(b"freedrop/group/remove/v1");
        out.extend_from_slice(&group.0);
        out.extend_from_slice(&self.target.0);
        out.extend_from_slice(&self.signer.0);
        out.extend_from_slice(&self.removed_at.to_be_bytes());
        out.extend_from_slice(&(self.keep.len() as u32).to_be_bytes());
        for kept in &self.keep {
            out.extend_from_slice(&kept.0);
        }
        out
    }
}

/// One generation of the discovery secret.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretEntry {
    pub generation: u64,
    #[serde(with = "crate::util::bytes")]
    pub secret: [u8; 32],
    /// Hash of the set of killed records this secret was created for.
    #[serde(with = "crate::util::bytes")]
    pub scope: [u8; 32],
}

impl fmt::Debug for SecretEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SecretEntry(generation {})", self.generation)
    }
}

/// Display information about a member; not signed, purely cosmetic.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberHint {
    pub id: DeviceId,
    pub name: String,
    pub kind: DeviceKind,
}

/// Serialised group state: what is stored on disk and exchanged between
/// members. `secrets` and `hints` are only filled in for current members.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupBundle {
    pub founder: Founder,
    #[serde(default)]
    pub records: Vec<AddRecord>,
    #[serde(default)]
    pub tombstones: Vec<Tombstone>,
    #[serde(default)]
    pub secrets: Vec<SecretEntry>,
    #[serde(default)]
    pub hints: Vec<MemberHint>,
}

/// Result of evaluating all statements.
#[derive(Clone, Default)]
struct View {
    /// Current members and their keys.
    members: BTreeMap<DeviceId, PublicKey>,
    /// Records that currently confer membership (including the root).
    live: BTreeMap<RecordId, DeviceId>,
    /// Killed records.
    dead: BTreeSet<RecordId>,
    /// Every device that ever held a correctly signed record.
    ever: BTreeSet<DeviceId>,
}

/// The local replica of the group.
#[derive(Clone)]
pub struct Group {
    founder: Founder,
    records: Vec<AddRecord>,
    tombstones: Vec<Tombstone>,
    secrets: Vec<SecretEntry>,
    hints: BTreeMap<DeviceId, MemberHint>,
    view: View,
}

impl Group {
    /// Found a new group with `identity` as its only member.
    pub fn create(identity: &Identity) -> Group {
        let mut group = Group {
            founder: Founder {
                key: identity.public_key(),
                nonce: random_bytes(),
            },
            records: Vec::new(),
            tombstones: Vec::new(),
            secrets: Vec::new(),
            hints: BTreeMap::new(),
            view: View::default(),
        };
        group.refresh(&identity.device_id());
        group
    }

    /// Adopt a group received from another member (pairing) or loaded from
    /// disk. Fails unless `me` is a member of the result.
    pub fn from_bundle(bundle: GroupBundle, me: &DeviceId) -> Result<Group> {
        let mut group = Group {
            founder: bundle.founder.clone(),
            records: Vec::new(),
            tombstones: Vec::new(),
            secrets: Vec::new(),
            hints: BTreeMap::new(),
            view: View::default(),
        };
        group.merge(&bundle, me, None)?;
        if !group.is_member(me) {
            return Err(Error::Crypto(
                "group state does not include this device".into(),
            ));
        }
        if group.current_secret().is_none() {
            return Err(Error::Crypto("group state carries no usable secret".into()));
        }
        Ok(group)
    }

    pub fn id(&self) -> GroupId {
        self.founder.group_id()
    }

    /// Current members, including the local device.
    pub fn members(&self) -> impl Iterator<Item = DeviceId> + '_ {
        self.view.members.keys().copied()
    }

    pub fn is_member(&self, id: &DeviceId) -> bool {
        self.view.members.contains_key(id)
    }

    /// True if `id` holds or ever held a correctly signed record.
    pub fn was_ever_member(&self, id: &DeviceId) -> bool {
        self.view.ever.contains(id)
    }

    /// Devices that held a record once but are not members any more.
    pub fn former_members(&self) -> impl Iterator<Item = DeviceId> + '_ {
        self.view
            .ever
            .iter()
            .filter(|id| !self.view.members.contains_key(id))
            .copied()
    }

    pub fn member_key(&self, id: &DeviceId) -> Option<PublicKey> {
        self.view.members.get(id).copied()
    }

    pub fn hint(&self, id: &DeviceId) -> Option<&MemberHint> {
        self.hints.get(id)
    }

    /// Remember a member's display name. Returns true if something changed.
    pub fn set_hint(&mut self, hint: MemberHint) -> bool {
        if self.hints.get(&hint.id) == Some(&hint) {
            return false;
        }
        self.hints.insert(hint.id, hint);
        true
    }

    /// All retained secrets; the first one is the current one.
    pub fn secrets(&self) -> &[SecretEntry] {
        &self.secrets
    }

    /// The secret to announce with, if this replica has one for the current
    /// set of removals.
    pub fn current_secret(&self) -> Option<&SecretEntry> {
        let scope = self.scope();
        self.secrets.first().filter(|entry| entry.scope == scope)
    }

    /// Vouch for `device`, making it a member.
    pub fn endorse(&mut self, identity: &Identity, device: PublicKey, now_ms: u64) -> Result<()> {
        let me = identity.device_id();
        let parent = self
            .record_of(&me)
            .ok_or_else(|| Error::InvalidState("this device is not a group member".into()))?;
        if self.is_member(&device.device_id()) {
            return Ok(());
        }
        if self.records.len() >= MAX_RECORDS {
            return Err(Error::InvalidState("the group is full".into()));
        }
        let group = self.id();
        let mut record = AddRecord {
            device,
            parent,
            added_at: now_ms,
            sig: [0u8; 64],
        };
        record.sig = identity.sign(&record.payload(&group));
        self.records.push(record);
        self.refresh(&me);
        Ok(())
    }

    /// Remove `device` (which may be the local device: "leave").
    pub fn remove(&mut self, identity: &Identity, device: &DeviceId, now_ms: u64) -> Result<()> {
        let me = identity.device_id();
        let signer = self
            .record_of(&me)
            .ok_or_else(|| Error::InvalidState("this device is not a group member".into()))?;
        let targets: Vec<RecordId> = self
            .view
            .live
            .iter()
            .filter(|(_, owner)| *owner == device)
            .map(|(record, _)| *record)
            .collect();
        if targets.is_empty() {
            return Err(Error::DeviceNotFound(device.to_string()));
        }
        if self.tombstones.len() + targets.len() > MAX_TOMBSTONES {
            return Err(Error::InvalidState(
                "too many removals in this group".into(),
            ));
        }
        let group = self.id();
        for target in targets {
            let keep: Vec<RecordId> = self
                .records
                .iter()
                .filter(|record| record.parent == target)
                .map(|record| record.id(&group))
                .filter(|id| self.view.live.contains_key(id))
                .collect();
            let mut tombstone = Tombstone {
                target,
                signer,
                removed_at: now_ms,
                keep,
                sig: [0u8; 64],
            };
            tombstone.sig = identity.sign(&tombstone.payload(&group));
            self.tombstones.push(tombstone);
        }
        self.refresh(&me);
        Ok(())
    }

    /// Merge statements received from `sender`.
    ///
    /// Statements are self-authenticating, so they are merged no matter who
    /// delivers them. The private part of the bundle (secrets, name hints) is
    /// only taken over if `sender` is a member once the statements are
    /// merged; `None` stands for a trusted local source such as the disk.
    ///
    /// Returns true if the replica changed.
    pub fn merge(
        &mut self,
        bundle: &GroupBundle,
        me: &DeviceId,
        sender: Option<&DeviceId>,
    ) -> Result<bool> {
        if bundle.founder != self.founder {
            return Err(Error::InvalidInput(
                "bundle belongs to a different group".into(),
            ));
        }
        if bundle.records.len() > MAX_RECORDS
            || bundle.tombstones.len() > MAX_TOMBSTONES
            || bundle.tombstones.iter().any(|t| t.keep.len() > MAX_KEEP)
            || bundle.secrets.len() > MAX_SECRETS * 4
        {
            return Err(Error::InvalidInput("group bundle is too large".into()));
        }
        let before = self.digest();
        let hints_before = self.hints.clone();

        let group = self.id();
        let known: BTreeSet<RecordId> = self.records.iter().map(|r| r.id(&group)).collect();
        for record in &bundle.records {
            if !known.contains(&record.id(&group)) && self.records.len() < MAX_RECORDS * 2 {
                self.records.push(record.clone());
            }
        }
        for tombstone in &bundle.tombstones {
            if !self.tombstones.contains(tombstone) && self.tombstones.len() < MAX_TOMBSTONES * 2 {
                self.tombstones.push(tombstone.clone());
            }
        }
        self.view = evaluate(&self.founder, &mut self.records, &mut self.tombstones);

        if sender.is_none_or(|sender| self.is_member(sender)) {
            for entry in &bundle.secrets {
                if !self.secrets.contains(entry) {
                    self.secrets.push(entry.clone());
                }
            }
            for hint in &bundle.hints {
                self.hints.entry(hint.id).or_insert_with(|| hint.clone());
            }
        }
        self.settle(me);
        Ok(self.digest() != before || self.hints != hints_before)
    }

    /// Export the replica. Secrets and hints are included only on request.
    pub fn bundle(&self, include_private: bool) -> GroupBundle {
        GroupBundle {
            founder: self.founder.clone(),
            records: self.records.clone(),
            tombstones: self.tombstones.clone(),
            secrets: if include_private {
                self.secrets.clone()
            } else {
                Vec::new()
            },
            hints: if include_private {
                self.hints.values().cloned().collect()
            } else {
                Vec::new()
            },
        }
    }

    /// Fingerprint of the replica; equal digests mean two members agree.
    pub fn digest(&self) -> [u8; 32] {
        let group = self.id();
        let mut records: Vec<RecordId> = self.records.iter().map(|r| r.id(&group)).collect();
        records.sort();
        let mut tombstones: Vec<&[u8; 64]> = self.tombstones.iter().map(|t| &t.sig).collect();
        tombstones.sort();
        let mut parts: Vec<&[u8]> = vec![b"freedrop/group/digest/v1", &group.0];
        for record in &records {
            parts.push(&record.0);
        }
        parts.push(b"|");
        for sig in &tombstones {
            parts.push(sig.as_slice());
        }
        parts.push(b"|");
        if let Some(current) = self.current_secret() {
            parts.push(&current.secret);
        }
        sha256(&parts)
    }

    /// A live record of `device`, if it is a member.
    fn record_of(&self, device: &DeviceId) -> Option<RecordId> {
        self.view
            .live
            .iter()
            .find(|(_, owner)| *owner == device)
            .map(|(record, _)| *record)
    }

    /// Hash of the set of killed records.
    fn scope(&self) -> [u8; 32] {
        let mut parts: Vec<&[u8]> = vec![b"freedrop/group/scope/v1", &self.founder.nonce];
        for record in &self.view.dead {
            parts.push(&record.0);
        }
        sha256(&parts)
    }

    /// Re-evaluate membership after a local change.
    fn refresh(&mut self, me: &DeviceId) {
        self.view = evaluate(&self.founder, &mut self.records, &mut self.tombstones);
        self.settle(me);
    }

    /// Drop hints of non-members and bring the secret list in order,
    /// creating a new secret if the set of removals has none yet.
    fn settle(&mut self, me: &DeviceId) {
        let members = &self.view.members;
        self.hints.retain(|id, _| members.contains_key(id));

        let scope = self.scope();
        let mut seen = BTreeSet::new();
        self.secrets
            .retain(|entry| seen.insert((entry.generation, entry.secret)));
        let has_current = self.secrets.iter().any(|entry| entry.scope == scope);
        if !has_current && self.view.members.contains_key(me) {
            let generation = self.secrets.iter().map(|e| e.generation).max().unwrap_or(0) + 1;
            self.secrets.push(SecretEntry {
                generation,
                secret: random_bytes(),
                scope,
            });
        }
        // Current secret first (ties between concurrently created secrets are
        // broken deterministically), then the most recent older ones.
        self.secrets.sort_by(|a, b| {
            let a_current = a.scope == scope;
            let b_current = b.scope == scope;
            b_current
                .cmp(&a_current)
                .then(b.generation.cmp(&a.generation))
                .then(b.secret.cmp(&a.secret))
        });
        self.secrets.truncate(MAX_SECRETS);
    }
}

/// Evaluate all statements; drops the ones that do not verify.
fn evaluate(
    founder: &Founder,
    records: &mut Vec<AddRecord>,
    tombstones: &mut Vec<Tombstone>,
) -> View {
    let group = founder.group_id();
    let root = founder.root();
    let founder_id = founder.key.device_id();

    // 1. Signature chains, ignoring removals: which records are genuine?
    let ids: Vec<RecordId> = records.iter().map(|r| r.id(&group)).collect();
    let mut genuine: BTreeMap<RecordId, PublicKey> = BTreeMap::from([(root, founder.key)]);
    let mut status: Vec<Option<bool>> = vec![None; records.len()];
    loop {
        let mut progress = false;
        for (index, record) in records.iter().enumerate() {
            if status[index].is_some() {
                continue;
            }
            let Some(parent_key) = genuine.get(&record.parent).copied() else {
                continue;
            };
            let ok = identity::verify(&parent_key, &record.payload(&group), &record.sig);
            status[index] = Some(ok);
            if ok {
                genuine.insert(ids[index], record.device);
            }
            progress = true;
        }
        if !progress {
            break;
        }
    }
    let mut index = 0;
    records.retain(|_| {
        let keep = status[index] == Some(true);
        index += 1;
        keep
    });

    // 2. Tombstones signed by any genuine record holder.
    tombstones.retain(|tombstone| {
        genuine
            .get(&tombstone.signer)
            .is_some_and(|key| identity::verify(key, &tombstone.payload(&group), &tombstone.sig))
    });
    let mut dead: BTreeSet<RecordId> = BTreeSet::new();
    let mut keep: BTreeMap<RecordId, BTreeSet<RecordId>> = BTreeMap::new();
    for tombstone in tombstones.iter() {
        dead.insert(tombstone.target);
        let kept: BTreeSet<RecordId> = tombstone.keep.iter().copied().collect();
        keep.entry(tombstone.target)
            .and_modify(|existing| existing.retain(|id| kept.contains(id)))
            .or_insert(kept);
    }

    // 3. Intact chains: a record counts if its parent's chain is intact and
    //    the parent was not killed, or was killed but kept this child.
    let mut intact: BTreeSet<RecordId> = BTreeSet::from([root]);
    loop {
        let mut progress = false;
        for record in records.iter() {
            let id = record.id(&group);
            if intact.contains(&id) || !intact.contains(&record.parent) {
                continue;
            }
            if dead.contains(&record.parent)
                && !keep
                    .get(&record.parent)
                    .is_some_and(|kept| kept.contains(&id))
            {
                continue;
            }
            intact.insert(id);
            progress = true;
        }
        if !progress {
            break;
        }
    }

    let mut view = View {
        dead,
        ..View::default()
    };
    view.ever = genuine.values().map(PublicKey::device_id).collect();
    if !view.dead.contains(&root) {
        view.live.insert(root, founder_id);
        view.members.insert(founder_id, founder.key);
    }
    for record in records.iter() {
        let id = record.id(&group);
        if intact.contains(&id) && !view.dead.contains(&id) {
            let device = record.device.device_id();
            view.live.insert(id, device);
            view.members.insert(device, record.device);
        }
    }
    view
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: u64 = 1_800_000_000_000;

    struct Dev {
        identity: Identity,
        group: Option<Group>,
    }

    impl Dev {
        fn new() -> Dev {
            Dev {
                identity: Identity::generate(),
                group: None,
            }
        }
        fn id(&self) -> DeviceId {
            self.identity.device_id()
        }
        fn g(&self) -> &Group {
            self.group.as_ref().unwrap()
        }
        fn found(&mut self) {
            self.group = Some(Group::create(&self.identity));
        }
        /// `self` shows the code, `joiner` enters it.
        fn pair(&mut self, joiner: &mut Dev) {
            let group = self.group.as_mut().unwrap();
            group
                .endorse(&self.identity, joiner.identity.public_key(), T)
                .unwrap();
            joiner.group = Some(Group::from_bundle(group.bundle(true), &joiner.id()).unwrap());
        }
        fn remove(&mut self, target: &DeviceId) {
            let identity = &self.identity;
            self.group
                .as_mut()
                .unwrap()
                .remove(identity, target, T + 1)
                .unwrap();
        }
        /// Two-way sync as performed by the node: the initiator sends its
        /// replica, the responder merges and answers with the result.
        fn sync(&mut self, other: &mut Dev) {
            let (a_id, b_id) = (self.id(), other.id());
            let a = self.group.as_mut().unwrap();
            let b = other.group.as_mut().unwrap();
            let to_b = a.bundle(a.is_member(&b_id));
            b.merge(&to_b, &b_id, Some(&a_id)).unwrap();
            let to_a = b.bundle(b.is_member(&a_id));
            a.merge(&to_a, &a_id, Some(&b_id)).unwrap();
        }
    }

    fn members(dev: &Dev) -> BTreeSet<DeviceId> {
        dev.g().members().collect()
    }

    #[test]
    fn two_devices_pair() {
        let (mut a, mut b) = (Dev::new(), Dev::new());
        a.found();
        a.pair(&mut b);
        assert_eq!(members(&a), BTreeSet::from([a.id(), b.id()]));
        assert_eq!(members(&a), members(&b));
        assert_eq!(a.g().digest(), b.g().digest());
        assert_eq!(
            a.g().current_secret().unwrap().secret,
            b.g().current_secret().unwrap().secret
        );
    }

    #[test]
    fn third_device_introduces_itself_to_a_stale_member() {
        let (mut a, mut b, mut c) = (Dev::new(), Dev::new(), Dev::new());
        a.found();
        a.pair(&mut b);
        // B pairs C while A is away.
        b.pair(&mut c);
        assert!(!a.g().is_member(&c.id()));
        // C reaches A directly; A can verify B's signature on C's record.
        c.sync(&mut a);
        assert_eq!(members(&a), BTreeSet::from([a.id(), b.id(), c.id()]));
        assert_eq!(a.g().digest(), c.g().digest());
    }

    #[test]
    fn removal_propagates_and_rotates_the_secret() {
        let (mut a, mut b, mut c) = (Dev::new(), Dev::new(), Dev::new());
        a.found();
        a.pair(&mut b);
        a.pair(&mut c);
        b.sync(&mut c);
        let old_secret = a.g().current_secret().unwrap().secret;

        a.remove(&c.id());
        assert!(!a.g().is_member(&c.id()));
        assert_eq!(a.g().former_members().collect::<Vec<_>>(), vec![c.id()]);
        let new_secret = a.g().current_secret().unwrap().secret;
        assert_ne!(old_secret, new_secret);
        // The old secret is retained to recognise members that lag behind.
        assert!(a.g().secrets().iter().any(|s| s.secret == old_secret));

        a.sync(&mut b);
        assert_eq!(members(&b), BTreeSet::from([a.id(), b.id()]));
        assert_eq!(b.g().current_secret().unwrap().secret, new_secret);

        // The removed device learns about it but gets no new secret.
        a.sync(&mut c);
        assert!(!c.g().is_member(&c.id()));
        assert!(c.g().secrets().iter().all(|s| s.secret != new_secret));
    }

    #[test]
    fn removed_device_cannot_come_back_or_inject_devices() {
        let (mut a, mut b, mut stale, mut evil) = (Dev::new(), Dev::new(), Dev::new(), Dev::new());
        let mut x = Dev::new();
        a.found();
        a.pair(&mut b);
        a.pair(&mut stale);
        a.pair(&mut evil);
        b.sync(&mut stale);
        b.sync(&mut evil);
        stale.sync(&mut evil);

        a.remove(&evil.id());
        a.sync(&mut b);

        // The removed device vouches for an accomplice and reaches a member
        // that has not heard of the removal yet.
        let evil_identity = &evil.identity;
        evil.group
            .as_mut()
            .unwrap()
            .endorse(evil_identity, x.identity.public_key(), T + 5)
            .unwrap();
        x.group = Some(Group::from_bundle(evil.g().bundle(true), &x.id()).unwrap());
        evil.sync(&mut stale);
        assert!(
            stale.g().is_member(&x.id()),
            "stale member is fooled for now"
        );

        // An up-to-date member is not fooled, in either sync direction.
        x.sync(&mut b);
        assert!(!b.g().is_member(&x.id()));
        assert!(!b.g().is_member(&evil.id()));

        // As soon as the stale member hears the removal, both are gone.
        stale.sync(&mut b);
        assert_eq!(
            members(&stale),
            BTreeSet::from([a.id(), b.id(), stale.id()])
        );
        assert_eq!(members(&b), members(&stale));
        assert_eq!(b.g().digest(), stale.g().digest());
    }

    #[test]
    fn devices_added_by_a_removed_member_before_its_removal_stay() {
        let (mut a, mut b, mut c) = (Dev::new(), Dev::new(), Dev::new());
        a.found();
        a.pair(&mut b);
        b.pair(&mut c);
        b.sync(&mut a);
        a.remove(&b.id());
        assert_eq!(members(&a), BTreeSet::from([a.id(), c.id()]));
        a.sync(&mut c);
        assert_eq!(members(&c), BTreeSet::from([a.id(), c.id()]));
    }

    #[test]
    fn founder_can_be_removed() {
        let (mut a, mut b, mut c) = (Dev::new(), Dev::new(), Dev::new());
        a.found();
        a.pair(&mut b);
        a.pair(&mut c);
        b.sync(&mut c);
        b.remove(&a.id());
        b.sync(&mut c);
        assert_eq!(members(&b), BTreeSet::from([b.id(), c.id()]));
        assert_eq!(members(&c), BTreeSet::from([b.id(), c.id()]));
    }

    #[test]
    fn removed_device_can_be_paired_again() {
        let (mut a, mut b) = (Dev::new(), Dev::new());
        a.found();
        a.pair(&mut b);
        a.remove(&b.id());
        assert!(!a.g().is_member(&b.id()));
        let identity = &a.identity;
        a.group
            .as_mut()
            .unwrap()
            .endorse(identity, b.identity.public_key(), T + 10)
            .unwrap();
        assert!(a.g().is_member(&b.id()));
        b.group = Some(Group::from_bundle(a.g().bundle(true), &b.id()).unwrap());
        assert_eq!(members(&b), BTreeSet::from([a.id(), b.id()]));
    }

    #[test]
    fn leaving_is_a_self_removal() {
        let (mut a, mut b) = (Dev::new(), Dev::new());
        a.found();
        a.pair(&mut b);
        let me = b.id();
        b.remove(&me);
        assert!(!b.g().is_member(&me));
        b.sync(&mut a);
        assert_eq!(members(&a), BTreeSet::from([a.id()]));
    }

    #[test]
    fn forged_statements_are_dropped() {
        let (mut a, mut b) = (Dev::new(), Dev::new());
        let outsider = Dev::new();
        a.found();
        a.pair(&mut b);
        let group = a.g().id();
        let root = a.g().founder.root();

        // A record with a signature by someone who holds no record.
        let mut forged = AddRecord {
            device: outsider.identity.public_key(),
            parent: root,
            added_at: T,
            sig: [0u8; 64],
        };
        forged.sig = outsider.identity.sign(&forged.payload(&group));
        // A tombstone by the same outsider against the founder.
        let mut tombstone = Tombstone {
            target: root,
            signer: forged.id(&group),
            removed_at: T,
            keep: vec![],
            sig: [0u8; 64],
        };
        tombstone.sig = outsider.identity.sign(&tombstone.payload(&group));

        let mut bundle = a.g().bundle(false);
        bundle.records.push(forged);
        bundle.tombstones.push(tombstone);
        let me = b.id();
        let changed = b
            .group
            .as_mut()
            .unwrap()
            .merge(&bundle, &me, Some(&a.id()))
            .unwrap();
        assert!(!changed);
        assert_eq!(members(&b), BTreeSet::from([a.id(), b.id()]));
        assert!(!b.g().was_ever_member(&outsider.id()));
    }

    #[test]
    fn statements_from_another_group_do_not_transfer() {
        let (mut a, mut b, mut other, mut victim) =
            (Dev::new(), Dev::new(), Dev::new(), Dev::new());
        a.found();
        a.pair(&mut b);
        other.found();
        other.pair(&mut victim);
        let me = b.id();
        assert!(
            b.group
                .as_mut()
                .unwrap()
                .merge(&other.g().bundle(true), &me, None)
                .is_err()
        );

        // Replaying a record signed for group 2 inside group 1 fails because
        // the signature covers the group id.
        let mut bundle = a.g().bundle(false);
        bundle.records.extend(other.g().bundle(false).records);
        b.group
            .as_mut()
            .unwrap()
            .merge(&bundle, &me, Some(&a.id()))
            .unwrap();
        assert!(!b.g().is_member(&victim.id()));
    }

    #[test]
    fn merge_is_order_independent() {
        let (mut a, mut b, mut c, mut d) = (Dev::new(), Dev::new(), Dev::new(), Dev::new());
        a.found();
        a.pair(&mut b);
        a.pair(&mut c);
        b.sync(&mut c);
        // Concurrent changes: A removes C, B adds D.
        a.remove(&c.id());
        b.pair(&mut d);

        let mut left = a.g().clone();
        left.merge(&b.g().bundle(true), &a.id(), Some(&b.id()))
            .unwrap();
        let mut right = b.g().clone();
        right
            .merge(&a.g().bundle(true), &b.id(), Some(&a.id()))
            .unwrap();

        let expected = BTreeSet::from([a.id(), b.id(), d.id()]);
        assert_eq!(left.members().collect::<BTreeSet<_>>(), expected);
        assert_eq!(right.members().collect::<BTreeSet<_>>(), expected);
        assert_eq!(left.digest(), right.digest());
        // Merging again changes nothing.
        assert!(
            !left
                .merge(&right.bundle(true), &a.id(), Some(&b.id()))
                .unwrap()
        );
    }

    #[test]
    fn concurrent_removals_converge_on_one_secret() {
        let (mut a, mut b, mut c, mut d) = (Dev::new(), Dev::new(), Dev::new(), Dev::new());
        a.found();
        a.pair(&mut b);
        a.pair(&mut c);
        a.pair(&mut d);
        a.sync(&mut b);
        a.remove(&c.id());
        b.remove(&d.id());
        a.sync(&mut b);
        assert_eq!(members(&a), BTreeSet::from([a.id(), b.id()]));
        assert_eq!(members(&a), members(&b));
        assert_eq!(
            a.g().current_secret().unwrap().secret,
            b.g().current_secret().unwrap().secret
        );
        assert_eq!(a.g().digest(), b.g().digest());
    }

    #[test]
    fn bundle_survives_json_and_cbor() {
        let (mut a, mut b) = (Dev::new(), Dev::new());
        a.found();
        a.pair(&mut b);
        a.remove(&b.id());
        let bundle = a.g().bundle(true);

        let json = serde_json::to_string(&bundle).unwrap();
        assert_eq!(serde_json::from_str::<GroupBundle>(&json).unwrap(), bundle);

        let mut cbor = Vec::new();
        ciborium::into_writer(&bundle, &mut cbor).unwrap();
        assert_eq!(
            ciborium::from_reader::<GroupBundle, _>(cbor.as_slice()).unwrap(),
            bundle
        );

        let restored = Group::from_bundle(bundle, &a.id()).unwrap();
        assert_eq!(restored.digest(), a.g().digest());
    }

    #[test]
    fn non_members_cannot_endorse_or_remove() {
        let (mut a, mut b) = (Dev::new(), Dev::new());
        let c = Dev::new();
        a.found();
        a.pair(&mut b);
        a.remove(&b.id());
        a.sync(&mut b);
        let identity = &b.identity;
        let group = b.group.as_mut().unwrap();
        assert!(group.endorse(identity, c.identity.public_key(), T).is_err());
        assert!(group.remove(identity, &a.id(), T).is_err());
    }
}
