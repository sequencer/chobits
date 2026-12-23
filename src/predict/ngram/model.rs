//! Counts, interpolated absolute-discounting trigram chain, hygiene state, and learning.
//! Adapted from `oh-my-pi` (`crates/predict/src/ngram/model.rs`, MIT License).

use super::{
    hygiene::{for_each_neighbour, for_each_slip},
    structures::{FastMap, Fenwick, Followers, IdTable, MaxTree},
    text::{BOS, Slot, case_tail_into, context_before, lowercase_into},
    vocab::Vocab,
    web::{NO_SLOT, WebPrior},
};
use crate::predict::prose;

#[derive(Clone, Debug)]
pub struct Params {
    pub paste_weight: f32,
    pub mu1: f64,
    pub d2: f64,
    pub mu2: f64,
    pub d3: f64,
    pub mu3: f64,
    pub web_bigram: f64,
    pub top_k: usize,
    pub min_count: u32,
    pub canonicalize: bool,
    pub canon_max_count: u32,
    pub canon_ratio: u32,
    pub case_prior: f64,
    pub case_strength: f64,
    pub cache_weight: f64,
    pub cache_decay: f64,
    pub cache_context_boost: f64,
    pub cache_window: usize,
    pub session_weight: f64,
    pub session_prompts: usize,
    pub show_threshold: f32,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            paste_weight: 0.25,
            mu1: 10_000.0,
            d2: 0.9,
            mu2: 2.0,
            d3: 0.9,
            mu3: 2.0,
            web_bigram: 1.0,
            top_k: 6,
            min_count: 2,
            canonicalize: true,
            canon_max_count: 3,
            canon_ratio: 3,
            case_prior: 0.97,
            case_strength: 2.0,
            cache_weight: 0.5,
            cache_decay: 500.0,
            cache_context_boost: 4.0,
            cache_window: 4000,
            session_weight: 0.02,
            session_prompts: 20,
            show_threshold: 0.15,
        }
    }
}

const TRUSTED: u8 = 1;
const SHADOWED: u8 = 2;
const WATCH: u8 = 4;

pub const NONE: u32 = u32::MAX;
const HYGIENE_MIN_CHARS: usize = 5;
const COMPACT_AT: usize = 4096;

#[derive(Clone, Default)]
pub struct Session {
    pub prompts: std::collections::VecDeque<Vec<u32>>,
    counts: FastMap<u32, u32>,
    sorted: Vec<(u32, u32)>,
}

impl Session {
    fn push(&mut self, words: Vec<u32>, capacity: usize, vocab: &Vocab) {
        if capacity == 0 {
            return;
        }
        for &id in &words {
            *self.counts.entry(id).or_default() += 1;
        }
        self.prompts.push_back(words);
        while self.prompts.len() > capacity {
            if let Some(old) = self.prompts.pop_front() {
                for id in old {
                    if let Some(count) = self.counts.get_mut(&id) {
                        *count -= 1;
                        if *count == 0 {
                            self.counts.remove(&id);
                        }
                    }
                }
            }
        }
        self.resort(vocab);
    }

    fn resort(&mut self, vocab: &Vocab) {
        self.sorted.clear();
        self.sorted
            .extend(self.counts.iter().map(|(&id, &count)| (id, count)));
        self.sorted
            .sort_unstable_by(|a, b| vocab.word(a.0).cmp(vocab.word(b.0)));
    }

    pub fn range<'a>(&'a self, prefix: &str, vocab: &Vocab) -> &'a [(u32, u32)] {
        let lo = self
            .sorted
            .partition_point(|&(id, _)| vocab.word(id) < prefix);
        let len = self.sorted[lo..].partition_point(|&(id, _)| vocab.word(id).starts_with(prefix));
        &self.sorted[lo..lo + len]
    }

    fn remap(&mut self, remap: &[u32], vocab: &Vocab) {
        for prompt in &mut self.prompts {
            for id in prompt.iter_mut() {
                *id = remap[*id as usize];
            }
        }
        self.counts = self
            .counts
            .iter()
            .map(|(&id, &count)| (remap[id as usize], count))
            .collect();
        self.resort(vocab);
    }
}

pub struct Model {
    pub params: Params,
    pub web: &'static WebPrior,
    pub vocab: Vocab,
    pub count: Vec<f32>,
    pub raw: Vec<u32>,
    pub web_id: Vec<u32>,
    flags: Vec<u8>,
    pub ctx_slot: Vec<u32>,
    pub followers: Vec<Followers>,
    pub total: f64,
    pub web_to_id: Vec<u32>,
    fen: Fenwick,
    tree: MaxTree,
    pub pairs: IdTable<u32>,
    pub pair_total: Vec<f32>,
    pub pair_types: Vec<u32>,
    pub tri: IdTable<f32>,
    pub tails: FastMap<u32, Vec<(Box<str>, f32)>>,
    pub session: Session,
    pub bos: u32,
    pub version: u64,
    scratch: LearnScratch,
}

#[derive(Default)]
struct LearnScratch {
    chars: Vec<char>,
    buf: String,
    found: Vec<u32>,
    u: String,
    v: String,
    word: String,
    tail: String,
    folds: Vec<(u32, u32)>,
}

impl Model {
    pub fn new(params: Params, web: &'static WebPrior) -> Self {
        Self::with_words(params, web, Vec::new())
    }

    pub fn with_words(params: Params, web: &'static WebPrior, mut extra: Vec<&str>) -> Self {
        extra.push(BOS);
        extra.retain(|word| web.words.find(word).is_none());
        extra.sort_unstable();
        extra.dedup();
        let mut web_words = (0..web.len()).map(|i| web.words.get(i)).peekable();
        let mut extra_words = extra.into_iter().peekable();
        let merged = std::iter::from_fn(|| match (web_words.peek(), extra_words.peek()) {
            (Some(a), Some(b)) if b < a => extra_words.next(),
            (Some(_), _) => web_words.next(),
            (None, _) => extra_words.next(),
        });
        let vocab = Vocab::from_sorted(merged);
        let n = vocab.len();
        let mut web_id = vec![NONE; n];
        let mut web_to_id = vec![NONE; web.len()];
        let mut flags = vec![0u8; n];
        for (w, slot) in web_to_id.iter_mut().enumerate() {
            if let Some(id) = vocab.find(web.words.get(w)) {
                *slot = id;
                web_id[id as usize] = w as u32;
            }
        }
        for id in 0..n as u32 {
            let wid = web_id[id as usize];
            let web_ref = (wid != NONE).then_some(wid as usize);
            if web.trusted(vocab.word(id), web_ref) {
                flags[id as usize] = TRUSTED;
            }
        }
        let bos = vocab.find(BOS).unwrap_or(NONE);
        let mut model = Self {
            params,
            web,
            vocab,
            count: vec![0.0; n],
            raw: vec![0; n],
            web_id,
            flags,
            ctx_slot: vec![NONE; n],
            followers: Vec::new(),
            total: 0.0,
            web_to_id,
            fen: Fenwick::default(),
            tree: MaxTree::default(),
            pairs: IdTable::with_capacity(1024),
            pair_total: Vec::new(),
            pair_types: Vec::new(),
            tri: IdTable::with_capacity(1024),
            tails: FastMap::default(),
            session: Session::default(),
            bos,
            version: 0,
            scratch: LearnScratch::default(),
        };
        model.rebuild_ranges();
        model
    }

    #[inline]
    pub fn p0(&self, id: u32) -> f64 {
        let wid = self.web_id[id as usize];
        if wid == NONE {
            0.0
        } else {
            f64::from(self.web.p0[wid as usize])
        }
    }

    pub fn rebuild_ranges(&mut self) {
        let base = self.vocab.base_len();
        self.fen = Fenwick::new((0..base).map(|i| f64::from(self.count[i])));
        let mu1 = self.params.mu1;
        let scores = (0..base)
            .map(|i| (f64::from(self.count[i]) + mu1 * self.p0(i as u32)) as f32)
            .collect();
        self.tree = MaxTree::new(scores);
    }

    #[inline]
    pub fn count_sum(&self, lo: usize, hi: usize) -> f64 {
        self.fen.prefix(hi) - self.fen.prefix(lo)
    }

    #[inline]
    pub fn top_k(&self, lo: usize, hi: usize, k: usize, heap: &mut Vec<u32>, out: &mut Vec<u32>) {
        self.tree.top_k(lo, hi, k, heap, out);
    }

    #[inline]
    pub fn trusted(&self, id: u32) -> bool {
        self.flags[id as usize] & TRUSTED != 0
    }

    #[inline]
    pub fn eligible(&self, id: u32) -> bool {
        let flags = self.flags[id as usize];
        flags & TRUSTED != 0
            || (flags & SHADOWED == 0
                && (self.web_id[id as usize] != NONE || self.raw[id as usize] >= self.params.min_count))
    }

    pub fn resolve(&self, slot: Slot, word: &str) -> Option<u32> {
        match slot {
            Slot::None => None,
            Slot::Bos => Some(self.bos),
            Slot::Word => self.vocab.find(word),
        }
    }

    fn intern(&mut self, word: &str) -> u32 {
        let (id, fresh) = self.vocab.intern(word);
        if fresh {
            let trusted = self.web.trusted(word, None);
            self.count.push(0.0);
            self.raw.push(0);
            self.web_id.push(NONE);
            self.flags.push(if trusted { TRUSTED } else { 0 });
            self.ctx_slot.push(NONE);
            self.link_slips(id);
        }
        id
    }

    pub fn restore_session(&mut self, prompts: Vec<Vec<u32>>) {
        let mut session = Session::default();
        for prompt in prompts {
            session.push(prompt, self.params.session_prompts, &self.vocab);
        }
        self.session = session;
    }

    fn link_slips(&mut self, id: u32) {
        let word_chars = self.vocab.word(id).chars().count();
        if word_chars + 1 < HYGIENE_MIN_CHARS {
            return;
        }
        let trusted = self.trusted(id);
        if !trusted && word_chars < HYGIENE_MIN_CHARS {
            return;
        }
        let mut found = std::mem::take(&mut self.scratch.found);
        found.clear();
        self.collect_slips(id, &mut found);
        for &other in &found {
            if trusted {
                if !self.trusted(other) && self.vocab.word(other).chars().count() >= HYGIENE_MIN_CHARS {
                    self.flags[id as usize] |= WATCH;
                }
            } else if self.trusted(other) {
                self.flags[other as usize] |= WATCH;
            }
        }
        self.scratch.found = found;
    }

    fn collect_slips(&mut self, id: u32, out: &mut Vec<u32>) {
        let LearnScratch { chars, buf, word, .. } = &mut self.scratch;
        word.clear();
        word.push_str(self.vocab.word(id));
        let vocab = &self.vocab;
        for_each_slip(word, chars, buf, |candidate| {
            if let Some(other) = vocab.find(candidate)
                && !out.contains(&other)
            {
                out.push(other);
            }
        });
    }

    fn refresh_shadow(&mut self, id: u32) {
        let mut found = std::mem::take(&mut self.scratch.found);
        found.clear();
        self.collect_slips(id, &mut found);
        let floor = (f64::from(self.raw[id as usize]) / 3.0).max(3.0);
        let hit = found
            .iter()
            .any(|&other| self.trusted(other) && f64::from(self.raw[other as usize]) >= floor);
        for &other in &found {
            if self.trusted(other) {
                self.flags[other as usize] |= WATCH;
            }
        }
        self.scratch.found = found;
        if hit {
            self.flags[id as usize] |= SHADOWED;
        } else {
            self.flags[id as usize] &= !SHADOWED;
        }
    }

    fn touch_hygiene(&mut self, id: u32) {
        if !self.params.canonicalize {
            return;
        }
        let flags = self.flags[id as usize];
        if flags & TRUSTED == 0 {
            if self.vocab.word(id).chars().count() >= HYGIENE_MIN_CHARS {
                self.refresh_shadow(id);
            }
            return;
        }
        if flags & WATCH == 0 {
            return;
        }
        let mut found = std::mem::take(&mut self.scratch.found);
        found.clear();
        self.collect_slips(id, &mut found);
        let neighbours: Vec<u32> = found
            .iter()
            .copied()
            .filter(|&other| {
                !self.trusted(other)
                    && self.raw[other as usize] > 0
                    && self.vocab.word(other).chars().count() >= HYGIENE_MIN_CHARS
            })
            .collect();
        self.scratch.found = found;
        for other in neighbours {
            self.refresh_shadow(other);
        }
    }

    pub fn sweep_hygiene(&mut self) {
        for id in 0..self.vocab.len() as u32 {
            self.flags[id as usize] &= TRUSTED;
        }
        if !self.params.canonicalize {
            return;
        }
        for id in 0..self.vocab.len() as u32 {
            if !self.trusted(id)
                && self.raw[id as usize] > 0
                && self.vocab.word(id).chars().count() >= HYGIENE_MIN_CHARS
            {
                self.refresh_shadow(id);
            }
        }
    }

    fn canonical(&mut self, id: u32) -> u32 {
        if !self.params.canonicalize
            || self.trusted(id)
            || self.vocab.word(id).chars().count() < HYGIENE_MIN_CHARS
        {
            return id;
        }
        let raw = self.raw[id as usize] + 1;
        let allow_web = self.raw[id as usize] < self.params.canon_max_count;
        let ratio = self.params.canon_ratio;
        let LearnScratch { chars, buf, word, .. } = &mut self.scratch;
        word.clear();
        word.push_str(self.vocab.word(id));
        let mut best = id;
        let mut best_score = 0.0f64;
        let (vocab, raws, web_id, flags, web) =
            (&self.vocab, &self.raw, &self.web_id, &self.flags, self.web);
        for_each_neighbour(word, chars, buf, |candidate| {
            let Some(other) = vocab.find(candidate) else {
                return;
            };
            let other_raw = raws[other as usize];
            let trusted = flags[other as usize] & TRUSTED != 0;
            let wid = web_id[other as usize];
            let web_count = if wid == NONE {
                0.0
            } else {
                f64::from(web.count[wid as usize])
            };
            let score = if other_raw > 0 {
                if other_raw < ratio * raw || (!trusted && other_raw < 10) {
                    return;
                }
                f64::from(other_raw) * 1e12 + web_count
            } else {
                if !allow_web || wid == NONE || !trusted {
                    return;
                }
                web_count
            };
            if score > best_score {
                best_score = score;
                best = other;
            }
        });
        best
    }

    pub fn learn(&mut self, prompt: &str) {
        self.version += 1;
        let words = prose::prose_words(prompt);
        if words.is_empty() {
            return;
        }
        let typed = prose::is_typed_like(prompt);
        let learnable = typed || prose::is_learnable(prompt);
        let weight = if typed { 1.0 } else { self.params.paste_weight };
        if weight <= 0.0 {
            return;
        }
        self.scratch.folds.clear();
        let mut session = Vec::new();
        for word in &words {
            let surface = &prompt[word.start..word.end];
            let mut u = std::mem::take(&mut self.scratch.u);
            let mut v = std::mem::take(&mut self.scratch.v);
            let context = context_before(prompt, word.start, &mut u, &mut v);
            let uid = self.event_context(context.u, &u);
            let vid = self.event_context(context.v, &v);
            self.scratch.u = u;
            self.scratch.v = v;

            let mut lower = std::mem::take(&mut self.scratch.word);
            lowercase_into(surface, &mut lower);
            let original = self.intern(&lower);
            self.scratch.word = lower;
            let target = if learnable {
                self.canonical(original)
            } else {
                original
            };
            if target != original {
                self.scratch.folds.push((original, target));
            }
            self.add(uid, vid, surface, target, weight);
            if learnable {
                self.raw[target as usize] += 1;
                self.touch_hygiene(target);
                if target != original {
                    self.raw[original as usize] += 1;
                    self.touch_hygiene(original);
                }
                session.push(target);
            }
        }
        if learnable {
            let capacity = self.params.session_prompts;
            let mut current = std::mem::take(&mut self.session);
            current.push(session, capacity, &self.vocab);
            self.session = current;
        }
        if self.vocab.overflow_len() >= COMPACT_AT {
            self.compact();
        }
    }

    fn event_context(&mut self, slot: Slot, word: &str) -> Option<u32> {
        match slot {
            Slot::None => None,
            Slot::Bos => Some(self.bos),
            Slot::Word => {
                let id = self.intern(word);
                Some(
                    self.scratch
                        .folds
                        .iter()
                        .find(|&&(from, _)| from == id)
                        .map_or(id, |&(_, to)| to),
                )
            }
        }
    }

    fn add(&mut self, u: Option<u32>, v: Option<u32>, surface: &str, w: u32, weight: f32) {
        self.count[w as usize] += weight;
        self.total += f64::from(weight);
        if (w as usize) < self.vocab.base_len() {
            self.fen.add(w as usize, f64::from(weight));
            let score = f64::from(self.count[w as usize]) + self.params.mu1 * self.p0(w);
            self.tree.set(w as usize, score as f32);
        }
        self.add_tail(w, surface, weight);
        let Some(v) = v else { return };
        let mut slot = self.ctx_slot[v as usize];
        if slot == NONE {
            slot = self.followers.len() as u32;
            self.followers.push(Followers::default());
            self.ctx_slot[v as usize] = slot;
        }
        self.followers[slot as usize].add(w, weight);
        let Some(u) = u else { return };
        let (pair_slot, fresh) = self.pairs.entry(u64::from(u) << 32 | u64::from(v));
        if fresh {
            *pair_slot = self.pair_total.len() as u32;
            self.pair_total.push(0.0);
            self.pair_types.push(0);
        }
        let pair = *pair_slot as usize;
        let (count, fresh) = self.tri.entry((pair as u64) << 32 | u64::from(w));
        *count += weight;
        if fresh {
            self.pair_types[pair] += 1;
        }
        self.pair_total[pair] += weight;
    }

    fn add_tail(&mut self, w: u32, surface: &str, weight: f32) {
        let mut tail = std::mem::take(&mut self.scratch.tail);
        case_tail_into(surface, &mut tail);
        let word = self.vocab.word(w);
        if tail != word && tail.chars().count() == word.chars().count() && tail.to_lowercase() == word {
            let tails = self.tails.entry(w).or_default();
            if let Some(entry) = tails.iter_mut().find(|(form, _)| **form == *tail) {
                entry.1 += weight;
            } else {
                tails.push((tail.as_str().into(), weight));
            }
        }
        self.scratch.tail = tail;
    }

    pub fn compact(&mut self) {
        let (vocab, remap) = self.vocab.compacted();
        let n = vocab.len();
        let permute = |values: &mut Vec<_>, fill| {
            let mut next = vec![fill; n];
            for (old, value) in values.iter().enumerate() {
                next[remap[old] as usize] = *value;
            }
            *values = next;
        };
        permute(&mut self.raw, 0);
        permute(&mut self.web_id, NONE);
        permute(&mut self.ctx_slot, NONE);
        let mut count = vec![0.0f32; n];
        let mut flags = vec![0u8; n];
        for old in 0..remap.len() {
            count[remap[old] as usize] = self.count[old];
            flags[remap[old] as usize] = self.flags[old];
        }
        self.count = count;
        self.flags = flags;
        for (w, id) in self.web_to_id.iter_mut().enumerate() {
            if *id != NONE {
                *id = remap[*id as usize];
            }
            debug_assert!(*id == NONE || self.web_id[*id as usize] == w as u32);
        }
        self.bos = remap[self.bos as usize];
        let mut order = Vec::new();
        for list in &mut self.followers {
            order.clear();
            order.extend(
                list.ids
                    .iter()
                    .zip(&list.counts)
                    .map(|(&id, &count)| (remap[id as usize], count)),
            );
            order.sort_unstable_by_key(|&(id, _)| id);
            list.ids.clear();
            list.counts.clear();
            for &(id, count) in &order {
                list.ids.push(id);
                list.counts.push(count);
            }
        }
        let mut pairs = IdTable::with_capacity(self.pairs.len());
        for (key, pair) in self.pairs.iter() {
            let (u, v) = ((key >> 32) as usize, (key & 0xffff_ffff) as usize);
            *pairs
                .entry(u64::from(remap[u]) << 32 | u64::from(remap[v]))
                .0 = pair;
        }
        self.pairs = pairs;
        let mut tri = IdTable::with_capacity(self.tri.len());
        for (key, count) in self.tri.iter() {
            let w = (key & 0xffff_ffff) as usize;
            *tri.entry(key & !0xffff_ffff | u64::from(remap[w])).0 = count;
        }
        self.tri = tri;
        self.tails = std::mem::take(&mut self.tails)
            .into_iter()
            .map(|(id, forms)| (remap[id as usize], forms))
            .collect();
        self.vocab = vocab;
        let mut session = std::mem::take(&mut self.session);
        session.remap(&remap, &self.vocab);
        self.session = session;
        self.rebuild_ranges();
        self.version += 1;
    }

    pub fn prune_trigrams(&mut self) {
        let mut renumber = vec![NONE; self.pair_total.len()];
        let (mut totals, mut types) = (Vec::new(), Vec::new());
        let kept = self.tri.iter().filter(|&(_, count)| count >= 1.0).count();
        let mut tri = IdTable::with_capacity(kept);
        for (key, count) in self.tri.iter().filter(|&(_, count)| count >= 1.0) {
            let pair = (key >> 32) as usize;
            if renumber[pair] == NONE {
                renumber[pair] = totals.len() as u32;
                totals.push(self.pair_total[pair]);
                types.push(self.pair_types[pair]);
            }
            *tri.entry(u64::from(renumber[pair]) << 32 | (key & 0xffff_ffff))
                .0 = count;
        }
        self.tri = tri;
        self.pair_total = totals;
        self.pair_types = types;
        let mut pairs = IdTable::with_capacity(self.pair_total.len());
        for (key, pair) in self.pairs.iter() {
            if renumber[pair as usize] != NONE {
                *pairs.entry(key).0 = renumber[pair as usize];
            }
        }
        self.pairs = pairs;
        self.version += 1;
    }

    pub fn case_prob(&self, id: u32, tail_prefix: &str, plain: bool, prior: f64) -> f64 {
        let count = f64::from(self.count[id as usize]);
        let mut other = 0.0f64;
        let mut compatible = 0.0f64;
        if let Some(tails) = self.tails.get(&id) {
            for (tail, n) in tails {
                other += f64::from(*n);
                if tail.starts_with(tail_prefix) {
                    compatible += f64::from(*n);
                }
            }
        }
        if plain {
            compatible += count - other;
        }
        let a = self.params.case_strength;
        (compatible + a * prior) / (count + a)
    }

    pub fn suffix(&self, id: u32, typed: &str, tail_prefix: &str) -> String {
        let word = self.vocab.word(id);
        let k = typed.chars().count();
        let word_head_end = word.char_indices().nth(k).map_or(word.len(), |(at, _)| at);
        let mut best: Option<&str> = (tail_prefix == &word[..word_head_end]).then_some(word);
        let mut best_count = if best.is_some() {
            f64::from(self.count[id as usize])
        } else {
            0.0
        };
        if let Some(tails) = self.tails.get(&id) {
            if best.is_some() {
                best_count -= tails.iter().map(|(_, n)| f64::from(*n)).sum::<f64>();
            }
            for (tail, n) in tails {
                if f64::from(*n) > best_count && tail.starts_with(tail_prefix) {
                    best = Some(tail);
                    best_count = f64::from(*n);
                }
            }
        }
        if let Some(form) = best {
            return form.chars().skip(k).collect();
        }
        plain_suffix(&word[word_head_end..], typed, k)
    }

    pub fn heap_bytes(&self) -> usize {
        let per_id = self.count.capacity() * 4
            + self.raw.capacity() * 4
            + self.web_id.capacity() * 4
            + self.flags.capacity()
            + self.ctx_slot.capacity() * 4
            + self.web_to_id.capacity() * 4;
        let followers: usize = self
            .followers
            .iter()
            .map(|f| f.heap_bytes() + size_of::<Followers>())
            .sum();
        let tails: usize = self
            .tails
            .values()
            .map(|forms| forms.iter().map(|(f, _)| f.len() + 24).sum::<usize>() + 48)
            .sum();
        per_id
            + self.vocab.heap_bytes()
            + followers
            + self.fen.heap_bytes()
            + self.tree.heap_bytes()
            + self.pairs.heap_bytes()
            + self.pair_total.capacity() * 4
            + self.pair_types.capacity() * 4
            + self.tri.heap_bytes()
            + tails
    }

    #[inline]
    pub fn followers_of(&self, v: u32) -> Option<&Followers> {
        let slot = self.ctx_slot[v as usize];
        (slot != NONE).then(|| &self.followers[slot as usize])
    }

    #[inline]
    pub fn web_slot_of(&self, v: u32) -> u32 {
        if v == self.bos {
            return self.web.slot(self.web.len());
        }
        let wid = self.web_id[v as usize];
        if wid == NONE {
            NO_SLOT
        } else {
            self.web.slot(wid as usize)
        }
    }
}

pub fn plain_suffix(rest: &str, typed: &str, k: usize) -> String {
    if k >= 2 && typed.chars().any(char::is_alphabetic) && !typed.chars().any(char::is_lowercase) {
        rest.to_uppercase()
    } else {
        rest.to_owned()
    }
}
