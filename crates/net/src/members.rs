//! A net's entries, and the member list they fold into.
//!
//! Entries are kept by hash and merge as a set, so any two devices that hold the same
//! entries agree on the members, whatever order the entries arrived in. Folding goes
//! through the entries parents first, ties broken by hash, and applies each one whose
//! signer is a member at that point. The rules:
//!
//! - Every signer traces back to `created`: an entry counts only if its signer is a member
//!   and it names the entry that made it one.
//! - A removal beats any add of the same key, and a removed key never comes back.
//! - Removing a member doesn't remove the members it added.
//! - A member removed by someone else keeps only the entries that removal knew about, which
//!   are its parents and theirs. So a stolen device that's been removed can't add a key
//!   afterwards, by naming old parents to look as if it had done so earlier.
//! - A removal always counts, so two members removing each other at once both go. A removed
//!   device can still remove others that way, which costs them a fresh join, but never
//!   gets anyone in. Daemons take entries only from members, which keeps that to the moments
//!   before a removal reaches them.
//! - None of this depends on the order ties are broken in, so picking hashes gains nothing.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap, HashSet};

use crate::entry::{Address, Change, Entry, EntryError, Hash, MAX_PARENTS, SignedEntry};
use crate::key::{PublicKey, SecretKey};

/// More entries than a net of people's devices makes in a lifetime. It bounds what a
/// misbehaving member can make every other device keep.
pub const MAX_ENTRIES: usize = 2000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub key: PublicKey,
    pub name: String,
    /// Where its daemon listens, for a device with one.
    pub address: Option<Address>,
    /// When it was added, on the clock of whoever added it.
    pub added_at_ms: i64,
    /// Who added it, and who typed its digits. None for the member that created the net.
    pub added_by: Option<PublicKey>,
    pub approved_by: Option<PublicKey>,
}

/// What a net's entries say.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Members {
    /// In the order they joined.
    pub members: Vec<Member>,
    /// Every key ever removed. None of them can be a member again.
    pub removed: HashSet<PublicKey>,
}

impl Members {
    pub fn get(&self, key: &PublicKey) -> Option<&Member> {
        self.members.iter().find(|member| &member.key == key)
    }

    pub fn contains(&self, key: &PublicKey) -> bool {
        self.get(key).is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NetError {
    #[error("{0}")]
    Entry(#[from] EntryError),
    #[error("that isn't the entry that starts a net")]
    NotCreated,
    #[error("this device isn't a member of the net")]
    NotMember,
    #[error("that device isn't a member of the net")]
    NoSuchMember,
    #[error("that device was removed from the net and can't join it again")]
    Removed,
}

#[derive(Debug, Clone)]
struct Kept {
    signed: SignedEntry,
    entry: Entry,
}

/// A net: its `created` entry, everything after it, and the members that makes.
#[derive(Debug, Clone)]
pub struct Net {
    id: Hash,
    domain: String,
    entries: BTreeMap<Hash, Kept>,
    members: Members,
}

impl Net {
    /// Starts a net with `key` as its first member, a daemon listening at `address`.
    pub fn create(
        key: &SecretKey,
        domain: &str,
        name: &str,
        address: Address,
        at_ms: i64,
    ) -> Result<Self, NetError> {
        let created = Entry {
            net: None,
            signer: key.public(),
            by: None,
            parents: vec![],
            at_ms,
            change: Change::Created {
                domain: domain.to_owned(),
                name: name.to_owned(),
                address,
            },
        };
        let signed = created.sign(key)?;
        Self::from_entries(signed.hash(), [signed])
    }

    /// The net whose `created` entry hashes to `id`, from entries that came from anywhere.
    /// Entries that don't belong are left out.
    pub fn from_entries(
        id: Hash,
        entries: impl IntoIterator<Item = SignedEntry>,
    ) -> Result<Self, NetError> {
        let entries: Vec<SignedEntry> = entries.into_iter().collect();
        let created = entries
            .iter()
            .find(|signed| signed.hash() == id)
            .ok_or(NetError::NotCreated)?;
        let entry = created.open()?;
        let Change::Created { domain, .. } = &entry.change else {
            return Err(NetError::NotCreated);
        };
        let mut net = Self {
            id,
            domain: domain.clone(),
            entries: BTreeMap::from([(
                id,
                Kept {
                    signed: created.clone(),
                    entry,
                },
            )]),
            members: Members::default(),
        };
        net.members = fold(id, &net.entries).members;
        net.merge(entries);
        Ok(net)
    }

    pub fn id(&self) -> Hash {
        self.id
    }

    /// The tailnet's MagicDNS domain, like `tail1234.ts.net`.
    pub fn domain(&self) -> &str {
        &self.domain
    }

    pub fn members(&self) -> &Members {
        &self.members
    }

    pub fn is_member(&self, key: &PublicKey) -> bool {
        self.members.contains(key)
    }

    pub fn entries(&self) -> impl Iterator<Item = &SignedEntry> {
        self.entries.values().map(|kept| &kept.signed)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn contains(&self, hash: &Hash) -> bool {
        self.entries.contains_key(hash)
    }

    /// The entries someone holding `have` lacks.
    pub fn missing_from<'a>(
        &'a self,
        have: impl IntoIterator<Item = &'a SignedEntry>,
    ) -> Vec<SignedEntry> {
        let have: HashSet<Hash> = have.into_iter().map(SignedEntry::hash).collect();
        self.entries
            .iter()
            .filter(|(hash, _)| !have.contains(hash))
            .map(|(_, kept)| kept.signed.clone())
            .collect()
    }

    /// Adds entries from another device and returns the ones that were new and kept. An
    /// entry is left out if its signature fails, it's from another net, an entry it names
    /// is missing, or its signer was never a member.
    pub fn merge(&mut self, entries: impl IntoIterator<Item = SignedEntry>) -> Vec<SignedEntry> {
        let mut candidates = self.entries.clone();
        let mut new = HashSet::new();
        for signed in entries {
            let hash = signed.hash();
            if candidates.contains_key(&hash) {
                continue;
            }
            let Ok(entry) = signed.open() else { continue };
            if entry.net != Some(self.id) {
                continue;
            }
            new.insert(hash);
            candidates.insert(hash, Kept { signed, entry });
        }
        if new.is_empty() {
            return vec![];
        }
        // Leaving one out can leave out the entries that name it, so this goes until
        // nothing changes.
        let mut members = loop {
            let before = candidates.len();
            loop {
                let complete = |kept: &Kept| {
                    kept.entry
                        .parents
                        .iter()
                        .chain(kept.entry.by.as_ref())
                        .all(|parent| candidates.contains_key(parent))
                };
                let missing: Vec<Hash> = candidates
                    .iter()
                    .filter(|(_, kept)| !complete(kept))
                    .map(|(hash, _)| *hash)
                    .collect();
                if missing.is_empty() {
                    break;
                }
                for hash in missing {
                    candidates.remove(&hash);
                }
            }
            let folded = fold(self.id, &candidates);
            candidates
                .retain(|hash, kept| *hash == self.id || folded.ever.contains(&kept.entry.signer));
            if candidates.len() == before {
                break folded.members;
            }
        };
        if candidates.len() > MAX_ENTRIES {
            // Over the limit, only what came in now is turned away.
            return vec![];
        }
        let added: Vec<SignedEntry> = candidates
            .iter()
            .filter(|(hash, _)| new.contains(hash))
            .map(|(_, kept)| kept.signed.clone())
            .collect();
        if !added.is_empty() {
            self.entries = candidates;
            std::mem::swap(&mut self.members, &mut members);
        }
        added
    }

    /// The entries nothing names yet, which a new entry names as its parents.
    fn heads(&self) -> Vec<Hash> {
        let named: HashSet<&Hash> = self
            .entries
            .values()
            .flat_map(|kept| &kept.entry.parents)
            .collect();
        let mut heads: Vec<Hash> = self
            .entries
            .keys()
            .filter(|hash| !named.contains(hash))
            .copied()
            .collect();
        // More heads than fit would mean many members writing at once, and the newest
        // knowledge of a few is enough to order a removal after them.
        heads.truncate(MAX_PARENTS);
        heads
    }

    /// The entry that made `key` a member.
    fn membership(&self, key: &PublicKey) -> Option<Hash> {
        let folded = fold(self.id, &self.entries);
        folded.membership.get(key).copied()
    }

    /// Signs a new entry as `signer` and keeps it.
    fn sign(
        &mut self,
        signer: &SecretKey,
        at_ms: i64,
        change: Change,
    ) -> Result<SignedEntry, NetError> {
        let by = self
            .membership(&signer.public())
            .ok_or(NetError::NotMember)?;
        let entry = Entry {
            net: Some(self.id),
            signer: signer.public(),
            by: Some(by),
            parents: self.heads(),
            at_ms,
            change,
        };
        let signed = entry.sign(signer)?;
        self.merge([signed.clone()]);
        Ok(signed)
    }

    pub fn add(
        &mut self,
        signer: &SecretKey,
        key: PublicKey,
        name: &str,
        address: Option<Address>,
        approved_by: PublicKey,
        at_ms: i64,
    ) -> Result<SignedEntry, NetError> {
        if self.members.removed.contains(&key) {
            return Err(NetError::Removed);
        }
        let change = Change::Added {
            key,
            name: name.to_owned(),
            address,
            approved_by,
        };
        self.sign(signer, at_ms, change)
    }

    pub fn remove(
        &mut self,
        signer: &SecretKey,
        key: PublicKey,
        at_ms: i64,
    ) -> Result<SignedEntry, NetError> {
        if !self.members.contains(&key) {
            return Err(NetError::NoSuchMember);
        }
        self.sign(signer, at_ms, Change::Removed { key })
    }

    /// Says the signer's daemon listens at `address` now.
    pub fn moved(
        &mut self,
        signer: &SecretKey,
        address: Address,
        at_ms: i64,
    ) -> Result<SignedEntry, NetError> {
        self.sign(signer, at_ms, Change::Moved { address })
    }
}

struct Folded {
    members: Members,
    /// Every key that was a member at some point, removed ones included.
    ever: HashSet<PublicKey>,
    membership: HashMap<PublicKey, Hash>,
}

/// The entries in an order where every entry comes after the ones it names, ties broken by
/// hash, so every device goes through them the same way.
fn order(entries: &BTreeMap<Hash, Kept>) -> Vec<Hash> {
    let mut waiting_on: HashMap<Hash, usize> = HashMap::new();
    let mut children: HashMap<Hash, Vec<Hash>> = HashMap::new();
    for (hash, kept) in entries {
        let parents: HashSet<&Hash> = kept
            .entry
            .parents
            .iter()
            .chain(kept.entry.by.as_ref())
            .filter(|parent| entries.contains_key(parent))
            .collect();
        waiting_on.insert(*hash, parents.len());
        for parent in parents {
            children.entry(*parent).or_default().push(*hash);
        }
    }
    let mut ready: BinaryHeap<Reverse<Hash>> = waiting_on
        .iter()
        .filter(|(_, count)| **count == 0)
        .map(|(hash, _)| Reverse(*hash))
        .collect();
    let mut order = Vec::with_capacity(entries.len());
    while let Some(Reverse(hash)) = ready.pop() {
        order.push(hash);
        for child in children.get(&hash).into_iter().flatten() {
            let count = waiting_on.get_mut(child).expect("every child is an entry");
            *count -= 1;
            if *count == 0 {
                ready.push(Reverse(*child));
            }
        }
    }
    order
}

/// The entries `from` knows about: its parents, theirs, and so on.
fn ancestors(entries: &BTreeMap<Hash, Kept>, from: &Hash) -> HashSet<Hash> {
    let mut seen = HashSet::new();
    let mut next: Vec<Hash> = entries[from].entry.parents.clone();
    while let Some(hash) = next.pop() {
        if seen.insert(hash)
            && let Some(kept) = entries.get(&hash)
        {
            next.extend(kept.entry.parents.iter().copied());
        }
    }
    seen
}

#[derive(Default)]
struct Replay {
    members: Vec<Member>,
    removed: HashSet<PublicKey>,
    ever: HashSet<PublicKey>,
    /// The entries that made each member one: `created`, or an `added` for it.
    memberships: HashMap<PublicKey, HashSet<Hash>>,
    first_membership: HashMap<PublicKey, Hash>,
    /// The entry each member's address comes from, to pick the newest.
    address_from: HashMap<PublicKey, (i64, Hash)>,
    /// Each signer's entries that counted, and whether each is a removal.
    applied_by: HashMap<PublicKey, Vec<(Hash, bool)>>,
    /// Each removed key's removals, with who signed each.
    removals: HashMap<PublicKey, Vec<(Hash, PublicKey)>>,
}

impl Replay {
    fn counts(&self, id: Hash, hash: &Hash, entry: &Entry) -> bool {
        match &entry.change {
            Change::Created { .. } => *hash == id,
            _ => entry.by.is_some_and(|by| {
                self.memberships
                    .get(&entry.signer)
                    .is_some_and(|memberships| memberships.contains(&by))
            }),
        }
    }

    fn apply(&mut self, hash: Hash, entry: &Entry) {
        let removal = matches!(entry.change, Change::Removed { .. });
        self.applied_by
            .entry(entry.signer)
            .or_default()
            .push((hash, removal));
        match &entry.change {
            Change::Created { name, address, .. } => {
                self.join(hash, entry, entry.signer, name, Some(address), None);
            }
            Change::Added {
                key,
                name,
                address,
                approved_by,
            } => {
                if !self.removed.contains(key) {
                    self.join(
                        hash,
                        entry,
                        *key,
                        name,
                        address.as_ref(),
                        Some(*approved_by),
                    );
                }
            }
            Change::Removed { key } => {
                self.removed.insert(*key);
                self.members.retain(|member| member.key != *key);
                self.removals
                    .entry(*key)
                    .or_default()
                    .push((hash, entry.signer));
            }
            Change::Moved { address } => {
                let stamp = (entry.at_ms, hash);
                let newer = self
                    .address_from
                    .get(&entry.signer)
                    .is_none_or(|from| stamp > *from);
                if let (true, Some(member)) = (
                    newer,
                    self.members.iter_mut().find(|m| m.key == entry.signer),
                ) {
                    member.address = Some(address.clone());
                    self.address_from.insert(entry.signer, stamp);
                }
            }
        }
    }

    fn join(
        &mut self,
        hash: Hash,
        entry: &Entry,
        key: PublicKey,
        name: &str,
        address: Option<&Address>,
        approved_by: Option<PublicKey>,
    ) {
        self.memberships.entry(key).or_default().insert(hash);
        if self.members.iter().any(|member| member.key == key) {
            return;
        }
        self.ever.insert(key);
        self.first_membership.insert(key, hash);
        if address.is_some() {
            self.address_from.insert(key, (entry.at_ms, hash));
        }
        self.members.push(Member {
            key,
            name: name.to_owned(),
            address: address.cloned(),
            added_at_ms: entry.at_ms,
            added_by: approved_by.map(|_| entry.signer),
            approved_by,
        });
    }
}

/// The entries `from` knows about, worked out once per entry.
fn known<'a>(
    entries: &BTreeMap<Hash, Kept>,
    memo: &'a mut HashMap<Hash, HashSet<Hash>>,
    from: &Hash,
) -> &'a HashSet<Hash> {
    memo.entry(*from)
        .or_insert_with(|| ancestors(entries, from))
}

/// Folds the entries into the members. Whether an entry counts depends only on what it
/// knew, never on where ties put it, so nobody gains by picking hashes:
///
/// - Its signer has to be a member through the entry it names, and must not have known of
///   its own removal.
/// - A removal always counts. Two members that remove each other at once both go, because
///   there's no telling that from a removed device backdating its answer.
/// - Anything else a removed member signed counts only if a removal of it by someone else
///   knew of it. Leaving it out can leave out members it added, so a pass that leaves
///   something out starts over. Only ever more is left out, so this ends.
fn fold(id: Hash, entries: &BTreeMap<Hash, Kept>) -> Folded {
    let order = order(entries);
    let mut excluded: HashSet<Hash> = HashSet::new();
    let mut memo: HashMap<Hash, HashSet<Hash>> = HashMap::new();
    loop {
        let mut replay = Replay::default();
        for hash in order.iter().filter(|hash| !excluded.contains(hash)) {
            let entry = &entries[hash].entry;
            if !replay.counts(id, hash, entry) {
                continue;
            }
            if let Some(removals) = replay.removals.get(&entry.signer) {
                let knew = known(entries, &mut memo, hash);
                if removals.iter().any(|(removal, _)| knew.contains(removal)) {
                    continue;
                }
            }
            replay.apply(*hash, entry);
        }
        let mut cut: Vec<Hash> = vec![];
        for (key, removals) in &replay.removals {
            let mut knew: HashSet<Hash> = HashSet::new();
            for (removal, signer) in removals {
                if signer != key {
                    knew.extend(known(entries, &mut memo, removal).iter().copied());
                }
            }
            if removals.iter().all(|(_, signer)| signer == key) {
                continue;
            }
            for (hash, removal) in replay.applied_by.get(key).into_iter().flatten() {
                if !removal && !knew.contains(hash) {
                    cut.push(*hash);
                }
            }
        }
        if cut.is_empty() {
            return Folded {
                members: Members {
                    members: replay.members,
                    removed: replay.removed,
                },
                ever: replay.ever,
                membership: replay.first_membership,
            };
        }
        excluded.extend(cut);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(host: &str) -> Address {
        Address {
            host: format!("{host}.tail1234.ts.net"),
            port: 7768,
        }
    }

    struct Device {
        key: SecretKey,
        net: Net,
    }

    fn create() -> Device {
        let key = SecretKey::generate();
        let net = Net::create(&key, "tail1234.ts.net", "laptop", address("laptop"), 1).unwrap();
        Device { key, net }
    }

    /// `by` adds a new device, which gets everything `by` knows.
    fn join(by: &mut Device, name: &str) -> Device {
        let key = SecretKey::generate();
        let approver = by.key.public();
        by.net
            .add(&by.key, key.public(), name, None, approver, 2)
            .unwrap();
        Device {
            key,
            net: by.net.clone(),
        }
    }

    fn sync(a: &mut Device, b: &mut Device) {
        let to_b: Vec<_> = a.net.entries().cloned().collect();
        let to_a: Vec<_> = b.net.entries().cloned().collect();
        b.net.merge(to_b);
        a.net.merge(to_a);
    }

    fn names(net: &Net) -> Vec<&str> {
        net.members()
            .members
            .iter()
            .map(|member| member.name.as_str())
            .collect()
    }

    #[test]
    fn a_new_net_has_its_creator() {
        let laptop = create();
        let members = laptop.net.members();
        assert_eq!(names(&laptop.net), ["laptop"]);
        assert_eq!(members.members[0].key, laptop.key.public());
        assert_eq!(members.members[0].address, Some(address("laptop")));
        assert_eq!(laptop.net.domain(), "tail1234.ts.net");
    }

    #[test]
    fn entries_merge_the_same_in_any_order() {
        let mut laptop = create();
        let mut phone = join(&mut laptop, "phone");
        let mut devbox = join(&mut phone, "devbox");
        let ipad = join(&mut devbox, "ipad");
        let entries: Vec<SignedEntry> = ipad.net.entries().cloned().collect();
        let id = laptop.net.id();
        let mut reversed = entries.clone();
        reversed.reverse();
        let forward = Net::from_entries(id, entries).unwrap();
        let backward = Net::from_entries(id, reversed).unwrap();
        assert_eq!(names(&forward), ["laptop", "phone", "devbox", "ipad"]);
        assert_eq!(forward.members(), backward.members());
        assert_eq!(
            forward.members().get(&ipad.key.public()).unwrap().added_by,
            Some(devbox.key.public())
        );

        sync(&mut laptop, &mut phone);
        assert_eq!(names(&laptop.net), ["laptop", "phone", "devbox"]);
    }

    #[test]
    fn a_removal_wins_and_the_key_never_comes_back() {
        let mut laptop = create();
        let mut phone = join(&mut laptop, "phone");
        let tablet_key = SecretKey::generate();
        let phone_key = phone.key.public();
        // The laptop removes the tablet before anyone knows it was added.
        let tablet = tablet_key.public();
        phone
            .net
            .add(&phone.key, tablet, "tablet", None, phone_key, 3)
            .unwrap();
        let removal = Entry {
            net: Some(laptop.net.id()),
            signer: laptop.key.public(),
            by: Some(laptop.net.id()),
            parents: vec![laptop.net.id()],
            at_ms: 4,
            change: Change::Removed { key: tablet },
        };
        laptop.net.merge([removal.sign(&laptop.key).unwrap()]);
        sync(&mut laptop, &mut phone);
        assert_eq!(names(&laptop.net), ["laptop", "phone"]);
        assert_eq!(laptop.net.members(), phone.net.members());

        let error = phone
            .net
            .add(&phone.key, tablet, "tablet", None, phone_key, 5)
            .unwrap_err();
        assert_eq!(error, NetError::Removed);
    }

    #[test]
    fn removing_a_member_keeps_the_members_it_added() {
        let mut laptop = create();
        let mut phone = join(&mut laptop, "phone");
        let _devbox = join(&mut phone, "devbox");
        sync(&mut laptop, &mut phone);
        let phone_key = phone.key.public();
        laptop.net.remove(&laptop.key, phone_key, 9).unwrap();
        assert_eq!(names(&laptop.net), ["laptop", "devbox"]);
        sync(&mut laptop, &mut phone);
        assert_eq!(names(&phone.net), ["laptop", "devbox"]);
    }

    #[test]
    fn a_removed_device_never_gets_anyone_in_whatever_the_hashes() {
        // Fresh keys give fresh hashes each round, so ties fall every way.
        for _ in 0..64 {
            let mut laptop = create();
            let mut stolen = join(&mut laptop, "phone");
            laptop
                .net
                .remove(&laptop.key, stolen.key.public(), 5)
                .unwrap();

            // The thief signs an add and a removal that name only what the phone knew
            // before, so they look as if they came first.
            let thief = SecretKey::generate();
            let phone = stolen.key.public();
            stolen
                .net
                .add(&stolen.key, thief.public(), "thief", None, phone, 4)
                .unwrap();
            laptop
                .net
                .merge(stolen.net.entries().cloned().collect::<Vec<_>>());
            assert_eq!(names(&laptop.net), ["laptop"]);

            // Its removal of the laptop can't be told from one made before it heard, so it
            // counts, but the thief still isn't in.
            stolen
                .net
                .remove(&stolen.key, laptop.key.public(), 6)
                .unwrap();
            let entries: Vec<SignedEntry> = stolen.net.entries().cloned().collect();
            laptop.net.merge(entries.clone());
            assert!(names(&laptop.net).is_empty());
            assert!(!laptop.net.is_member(&thief.public()));
            let mut reversed: Vec<SignedEntry> = laptop.net.entries().cloned().collect();
            reversed.reverse();
            let again = Net::from_entries(laptop.net.id(), reversed).unwrap();
            assert_eq!(again.members(), laptop.net.members());
        }
    }

    #[test]
    fn what_a_removed_member_did_before_its_removal_stays() {
        let mut laptop = create();
        let mut phone = join(&mut laptop, "phone");
        let _devbox = join(&mut phone, "devbox");
        sync(&mut laptop, &mut phone);
        laptop
            .net
            .remove(&laptop.key, phone.key.public(), 9)
            .unwrap();
        // Arriving again after the removal changes nothing.
        laptop
            .net
            .merge(phone.net.entries().cloned().collect::<Vec<_>>());
        assert_eq!(names(&laptop.net), ["laptop", "devbox"]);
    }

    #[test]
    fn two_members_removing_each_other_both_go() {
        let mut laptop = create();
        let mut phone = join(&mut laptop, "phone");
        let mut devbox = join(&mut laptop, "devbox");
        sync(&mut laptop, &mut phone);
        sync(&mut laptop, &mut devbox);
        sync(&mut phone, &mut devbox);
        phone
            .net
            .remove(&phone.key, devbox.key.public(), 5)
            .unwrap();
        devbox
            .net
            .remove(&devbox.key, phone.key.public(), 5)
            .unwrap();
        sync(&mut phone, &mut devbox);
        sync(&mut laptop, &mut phone);
        assert_eq!(phone.net.members(), devbox.net.members());
        assert_eq!(laptop.net.members(), devbox.net.members());
        assert_eq!(names(&laptop.net), ["laptop"]);
    }

    #[test]
    fn strangers_and_other_nets_are_left_out() {
        let mut laptop = create();
        let stranger = SecretKey::generate();
        let id = laptop.net.id();
        let forged = Entry {
            net: Some(id),
            signer: stranger.public(),
            by: Some(id),
            parents: vec![id],
            at_ms: 2,
            change: Change::Added {
                key: stranger.public(),
                name: "me".to_owned(),
                address: None,
                approved_by: laptop.key.public(),
            },
        };
        assert!(
            laptop
                .net
                .merge([forged.sign(&stranger).unwrap()])
                .is_empty()
        );

        let mut other = create();
        let mut elsewhere = join(&mut other, "phone");
        let entry = elsewhere
            .net
            .remove(&elsewhere.key, other.key.public(), 3)
            .unwrap();
        assert!(laptop.net.merge([entry]).is_empty());
        assert_eq!(laptop.net.len(), 1);
        assert_eq!(names(&laptop.net), ["laptop"]);
    }

    #[test]
    fn an_entry_whose_parents_are_missing_waits_out() {
        let mut laptop = create();
        let mut phone = join(&mut laptop, "phone");
        let tablet = join(&mut phone, "tablet");
        // Only the tablet's add, without the phone's.
        let lone: Vec<SignedEntry> = tablet
            .net
            .entries()
            .filter(|signed| !laptop.net.contains(&signed.hash()))
            .filter(|signed| {
                matches!(signed.open().unwrap().change, Change::Added { ref name, .. } if name == "tablet")
            })
            .cloned()
            .collect();
        let id = laptop.net.id();
        let created = laptop.net.entries().find(|signed| signed.hash() == id);
        let mut fresh = Net::from_entries(id, created.cloned()).unwrap();
        assert!(fresh.merge(lone).is_empty());
        assert_eq!(names(&fresh), ["laptop"]);
    }

    #[test]
    fn the_newest_address_a_member_gives_wins() {
        let mut laptop = create();
        let first = laptop.net.moved(&laptop.key, address("old"), 5).unwrap();
        let mut copy = laptop.net.clone();
        laptop.net.moved(&laptop.key, address("new"), 7).unwrap();
        copy.merge([first]);
        copy.merge(laptop.net.entries().cloned().collect::<Vec<_>>());
        let laptop_key = laptop.key.public();
        assert_eq!(
            copy.members().get(&laptop_key).unwrap().address,
            Some(address("new"))
        );
    }
}
