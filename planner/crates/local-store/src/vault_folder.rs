//! Append-only two-device exchange. Provider names are hints until the same
//! space, device and sequence are found inside authenticated snapshots.
use super::*;

const CHANGED: &str =
    "Состав папки изменился или не все файлы загрузились. Дождись синхронизации и повтори сверку.";
const MIXED: &str =
    "В папке уже есть другая пара устройств. Выбери отдельную папку для этих двух телефонов.";
const BAD_NAME: &str =
    "В папке есть неполная или переименованная версия. Проверь файлы DayVectorSync.";
const PREFIX: &str = "DayVectorSync-";

#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Stamp {
    space: String,
    source: String,
    seq: u64,
}
impl Stamp {
    pub(super) fn valid(&self, sender: &str) -> bool {
        uuid(&self.space)
            && uuid(&self.source)
            && self.source == sender
            && (1..u64::MAX).contains(&self.seq)
    }
    fn name(&self) -> String {
        format!(
            "{PREFIX}{}-{}-{:020}.dvault",
            self.space.replace('-', ""),
            self.source.replace('-', ""),
            self.seq
        )
    }
    fn parse(name: &str) -> Option<Self> {
        let mut it = name
            .strip_prefix(PREFIX)?
            .strip_suffix(".dvault")?
            .split('-');
        let space = Uuid::parse_str(it.next()?).ok()?.to_string();
        let source = Uuid::parse_str(it.next()?).ok()?.to_string();
        let seq = it.next()?.parse().ok()?;
        let item = Self { space, source, seq };
        (item.valid(&item.source) && item.name() == name).then_some(item)
    }
    fn load(&self, data: Vec<u8>, password: &str) -> StoreResult<Pack> {
        let pack = Pack::decode(data, password)?;
        if pack.stamp.as_ref() != Some(self)
            || pack.sender != self.source
            || !pack.extra.drafts.is_empty()
            || !pack.data.values.is_empty()
            || !pack.data.manifests.is_empty()
        {
            return Err(BAD_NAME.into());
        }
        Ok(pack)
    }
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FolderMark {
    space: String,
    device: String,
    seen: BTreeMap<String, u64>,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FolderCatalog {
    mark: FolderMark,
}
impl FolderCatalog {
    fn latest(&self, mine: bool) -> Option<Stamp> {
        self.mark
            .seen
            .iter()
            .find(|(id, _)| (*id == &self.mark.device) == mine)
            .map(|(source, &seq)| Stamp {
                space: self.mark.space.clone(),
                source: source.clone(),
                seq,
            })
    }
    pub fn sources(&self) -> Vec<String> {
        [true, false]
            .iter()
            .filter_map(|m| self.latest(*m).map(|s| s.name()))
            .collect()
    }
    pub fn matches<'a>(&self, names: impl IntoIterator<Item = &'a str>) -> bool {
        Self::parse(names, self.mark.device.clone(), Some(&self.mark)).is_ok_and(|v| v == *self)
    }
    fn parse<'a>(
        names: impl IntoIterator<Item = &'a str>,
        device: String,
        previous: Option<&FolderMark>,
    ) -> StoreResult<Self> {
        let mut seen = BTreeMap::<String, u64>::new();
        let mut space = previous.map(|p| p.space.clone());
        if previous.is_some_and(|p| p.device != device || !uuid(&p.space)) {
            return Err(CHANGED.into());
        }
        let mut distinct = BTreeSet::new();
        for name in names.into_iter().filter(|n| n.starts_with(PREFIX)) {
            let stamp = Stamp::parse(name).ok_or(BAD_NAME)?;
            if !distinct.insert(name) {
                return Err(CHANGED.into());
            }
            if space.get_or_insert(stamp.space.clone()) != &stamp.space {
                return Err(MIXED.into());
            }
            let n = seen.entry(stamp.source).or_insert(0);
            *n = (*n).max(stamp.seq);
            if seen.keys().filter(|k| **k != device).count() > 1 {
                return Err(MIXED.into());
            }
        }
        if previous.is_some_and(|p| {
            p.seen
                .iter()
                .any(|(id, n)| seen.get(id).is_none_or(|m| m < n))
        }) {
            return Err(CHANGED.into());
        }
        Ok(Self {
            mark: FolderMark {
                space: space.unwrap_or_else(|| Uuid::new_v4().to_string()),
                device,
                seen,
            },
        })
    }
    pub fn linked_count(&self) -> usize {
        self.mark.seen.len()
    }
    pub fn is_name(name: &str) -> bool {
        name.starts_with(PREFIX)
    }
}

pub struct FolderPlan {
    catalog: FolderCatalog,
    own: Option<Hash>,
    review: VaultPreview,
    password: Zeroizing<String>,
}
impl FolderPlan {
    pub fn automatic_allowed(&self) -> bool {
        let r = self.review.report();
        self.review.merging() && r.conflicts.is_empty() && !r.changes_visibility
    }
    pub fn review(&self) -> &VaultPreview {
        &self.review
    }
    pub fn catalog(&self) -> &FolderCatalog {
        &self.catalog
    }
    pub fn local_count(&self) -> usize {
        self.review.base.as_ref().map_or(0, |h| h.len())
    }
}
pub struct FolderWrite {
    pub mark: FolderMark,
    pub output: Option<(String, Vec<u8>)>,
}

pub(super) struct Publish<'a> {
    latest: Option<Hash>,
    stamp: &'a Stamp,
    password: &'a str,
    now: i64,
}
impl Publish<'_> {
    pub(super) fn encode(
        self,
        heads: Heads,
        mut data: Data,
        extra: Extra,
    ) -> StoreResult<Option<Vec<u8>>> {
        if self
            .latest
            .is_some_and(|h| fingerprint(&heads).ok() == Some(h))
        {
            return Ok(None);
        }
        data.values.clear();
        data.manifests.clear();
        let pack = Pack {
            data,
            extra,
            version: 1,
            created: self.now,
            sender: self.stamp.source.clone(),
            stamp: Some(self.stamp.clone()),
            clocks: heads.into_iter().map(|(k, v)| (k, v.clock)).collect(),
        };
        pack.verify()?;
        let serialized = Zeroizing::new(serde_json::to_vec(&pack)?);
        Ok(Some(vault_crypto::seal(serialized, self.password)?))
    }
}
impl Store {
    pub fn folder_catalog<'a>(
        &self,
        names: impl IntoIterator<Item = &'a str>,
        previous: Option<&FolderMark>,
    ) -> StoreResult<FolderCatalog> {
        allow_merge(&self.0)?;
        let device = identity(&self.0)?.unwrap_or_else(|| Uuid::new_v4().to_string());
        FolderCatalog::parse(names, device, previous)
    }
    /// The selected documents are read sequentially. Never keep two complete
    /// remote replicas in memory or hold a database lock during provider I/O.
    pub fn preview_folder<F>(
        &self,
        catalog: FolderCatalog,
        password: &str,
        now: i64,
        mut load: F,
    ) -> StoreResult<FolderPlan>
    where
        F: FnMut(&str) -> StoreResult<Vec<u8>>,
    {
        let own = if let Some(mine) = catalog.latest(true) {
            let snapshot = mine.load(load(&mine.name())?, password)?;
            let h = snapshot
                .verify()?
                .into_iter()
                .map(|(id, hash)| {
                    let clock = snapshot.clocks[&id].clone();
                    (id, Head { hash, clock })
                })
                .collect::<Heads>();
            Some(fingerprint(&h)?)
        } else {
            None
        };
        let pack = if let Some(peer) = catalog.latest(false) {
            peer.load(load(&peer.name())?, password)?
        } else {
            Pack {
                data: Data::default(),
                extra: Extra::default(),
                version: 1,
                created: now,
                sender: catalog.mark.device.clone(),
                stamp: None,
                clocks: BTreeMap::new(),
            }
        };
        let review = self.preview_pack(pack, true, Some(&catalog.mark.device))?;
        Ok(FolderPlan {
            catalog,
            own,
            review,
            password: Zeroizing::new(password.to_owned()),
        })
    }
    /// Produce only the state that was just reviewed. Return an immutable new
    /// document to write after commit. A failed upload can be retried later.
    pub fn apply_folder(
        &mut self,
        plan: &FolderPlan,
        take: &[bool],
        now: i64,
    ) -> StoreResult<FolderWrite> {
        let mut mark = plan.catalog.mark.clone();
        let seq = mark
            .seen
            .get(&mark.device)
            .copied()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(BAD_NAME)?;
        let stamp = Stamp {
            space: mark.space.clone(),
            source: mark.device.clone(),
            seq,
        };
        let bytes = self.apply_review(
            &plan.review,
            take,
            Some(Publish {
                stamp: &stamp,
                latest: plan.own,
                password: &plan.password,
                now,
            }),
        )?;
        let output = bytes.map(|b| {
            mark.seen.insert(mark.device.clone(), seq);
            (stamp.name(), b)
        });
        Ok(FolderWrite { mark, output })
    }
}
