//! The map of the beads (ARCHITECTURE 9.13): a position in two dimensions
//! for each bead, with beads of similar text near each other.
//!
//! The text of a bead gives a TF-IDF vector. Each bead has a link to its
//! [`NEIGHBOURS`] nearest beads by cosine, and a force layout of that graph
//! gives the positions. `<data>/projects/<hash>/map.json` keeps the
//! positions, so a new bead does not move the other beads.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use beadmux_beads::{Bead, BeadId};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};
use crate::fsutil::{atomic_write, read_optional};
use crate::paths::Paths;

/// The number of links from a bead to its nearest beads.
pub const NEIGHBOURS: usize = 3;
/// A link needs a cosine above this value.
const MIN_COSINE: f64 = 0.05;
/// The title counts this many times in the text of a bead.
const TITLE_WEIGHT: usize = 3;
/// The weight of a link is `LINK_GAIN * cosine`.
const LINK_GAIN: f64 = 4.0;
/// The pull to the centre keeps beads without a link on the map.
const GRAVITY: f64 = 1.0;
const FULL_STEPS: usize = 400;
const FULL_TEMP: f64 = 0.1;
const ADD_STEPS: usize = 100;
const ADD_TEMP: f64 = 0.02;
/// A full layout does about this many pair calculations at most. A larger
/// workspace gets fewer steps.
const PAIR_BUDGET: usize = 60_000_000;
const MIN_STEPS: usize = 30;
const PCA_STEPS: usize = 100;
/// The share of the layout size that the stored scale adds on each side.
const MARGIN: f64 = 0.15;

const STOP_WORDS: &[&str] = &[
    "all", "also", "and", "any", "are", "because", "been", "before", "being", "between", "both",
    "but", "can", "did", "does", "each", "for", "from", "has", "have", "how", "into", "its",
    "more", "must", "new", "not", "now", "one", "only", "other", "our", "out", "per", "same",
    "should", "such", "than", "that", "the", "their", "them", "then", "there", "they", "this",
    "too", "use", "used", "uses", "very", "via", "was", "what", "when", "where", "which", "who",
    "why", "will", "with", "you", "your",
];

/// The text of one bead for the map.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MapDoc {
    pub id: BeadId,
    /// The title, the description, the design and the acceptance criteria.
    pub text: String,
    pub created_at: DateTime<Utc>,
}

impl MapDoc {
    pub fn of(bead: &Bead) -> Self {
        let mut text = String::new();
        for _ in 0..TITLE_WEIGHT {
            text.push_str(&bead.title);
            text.push('\n');
        }
        let parts = [&bead.description, &bead.design, &bead.acceptance_criteria];
        for part in parts.into_iter().flatten() {
            text.push_str(part);
            text.push('\n');
        }
        Self {
            id: bead.id.clone(),
            text,
            created_at: bead.created_at,
        }
    }
}

/// The limits of the layout positions that the map shows.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Bounds {
    pub min_x: f64,
    pub max_x: f64,
    pub min_y: f64,
    pub max_y: f64,
}

impl Bounds {
    fn of(points: &[[f64; 2]]) -> Self {
        let (min_x, max_x) = range(points.iter().map(|p| p[0]));
        let (min_y, max_y) = range(points.iter().map(|p| p[1]));
        let (dx, dy) = ((max_x - min_x) * MARGIN, (max_y - min_y) * MARGIN);
        Self {
            min_x: min_x - dx,
            max_x: max_x + dx,
            min_y: min_y - dy,
            max_y: max_y + dy,
        }
    }

    /// The position as a share of the width and of the height, from 0 to 1.
    fn unit(&self, point: [f64; 2]) -> (f64, f64) {
        let share = |v: f64, min: f64, max: f64| {
            if max > min {
                ((v - min) / (max - min)).clamp(0.0, 1.0)
            } else {
                0.5
            }
        };
        (
            share(point[0], self.min_x, self.max_x),
            share(point[1], self.min_y, self.max_y),
        )
    }

    fn centre(&self) -> [f64; 2] {
        [
            (self.min_x + self.max_x) / 2.0,
            (self.min_y + self.max_y) / 2.0,
        ]
    }
}

/// The content of `map.json`: the scale and the layout position of each
/// bead, by its id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredMap {
    pub bounds: Bounds,
    pub points: BTreeMap<String, [f64; 2]>,
}

/// One bead on the map.
#[derive(Debug, Clone, PartialEq)]
pub struct MapPoint {
    pub id: BeadId,
    /// The position from the left side, from 0 to 1.
    pub x: f64,
    /// The position from the top, from 0 to 1.
    pub y: f64,
    /// The nearest beads by cosine, the nearest first, with the cosine.
    pub near: Vec<(BeadId, f64)>,
}

/// The map of the beads of one snapshot.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BeadMap {
    pub points: Vec<MapPoint>,
}

/// Makes the map of `docs`. A bead with a position in `stored` keeps it,
/// and only the other beads move. `fresh` makes a new layout of all beads.
/// A new layout also comes when less than half of the beads have a stored
/// position. The same input gives the same map.
pub fn layout(docs: &[MapDoc], stored: Option<&StoredMap>, fresh: bool) -> (StoredMap, BeadMap) {
    let n = docs.len();
    let vectors = vectors(docs);
    let near = nearest(&vectors);
    let known: Vec<Option<[f64; 2]>> = docs
        .iter()
        .map(|doc| stored.and_then(|s| s.points.get(doc.id.as_str()).copied()))
        .map(|p| p.filter(|p| p[0].is_finite() && p[1].is_finite()))
        .collect();
    let kept = known.iter().flatten().count();
    let (positions, bounds) = match stored {
        Some(stored) if !fresh && kept > 0 && kept * 2 >= n => {
            let positions = add_new(docs, &known, &near, &stored.bounds);
            (positions, stored.bounds)
        }
        _ => {
            let mut positions = start_positions(&vectors);
            let all: Vec<usize> = (0..n).collect();
            let steps = (PAIR_BUDGET / (n * n).max(1)).clamp(MIN_STEPS, FULL_STEPS);
            force(&mut positions, &near, &all, steps, FULL_TEMP);
            let bounds = Bounds::of(&positions);
            (positions, bounds)
        }
    };
    // Short numbers are the same after a write and a read of the file.
    let short = |v: f64| (v * 1e6).round() / 1e6;
    let positions: Vec<[f64; 2]> = positions
        .iter()
        .map(|p| [short(p[0]), short(p[1])])
        .collect();
    let bounds = Bounds {
        min_x: short(bounds.min_x),
        max_x: short(bounds.max_x),
        min_y: short(bounds.min_y),
        max_y: short(bounds.max_y),
    };
    let points = docs
        .iter()
        .zip(&positions)
        .zip(&near)
        .map(|((doc, &position), near)| {
            let (x, y) = bounds.unit(position);
            MapPoint {
                id: doc.id.clone(),
                x,
                y,
                near: near.iter().map(|&(j, s)| (docs[j].id.clone(), s)).collect(),
            }
        })
        .collect();
    let stored = StoredMap {
        bounds,
        points: docs
            .iter()
            .zip(&positions)
            .map(|(doc, &p)| (doc.id.as_str().to_owned(), p))
            .collect(),
    };
    (stored, BeadMap { points })
}

/// Gives each bead without a stored position a start at the centre of its
/// nearest beads with a position, then moves only these beads.
fn add_new(
    docs: &[MapDoc],
    known: &[Option<[f64; 2]>],
    near: &[Vec<(usize, f64)>],
    bounds: &Bounds,
) -> Vec<[f64; 2]> {
    let mut new: Vec<usize> = (0..docs.len()).filter(|&i| known[i].is_none()).collect();
    new.sort_by(|&a, &b| (docs[a].created_at, &docs[a].id).cmp(&(docs[b].created_at, &docs[b].id)));
    let centre = bounds.centre();
    let mut positions: Vec<[f64; 2]> = known.iter().map(|p| p.unwrap_or(centre)).collect();
    for (order, &i) in new.iter().enumerate() {
        let around: Vec<[f64; 2]> = near[i].iter().filter_map(|&(j, _)| known[j]).collect();
        let count = around.len().max(1) as f64;
        let base = if around.is_empty() {
            centre
        } else {
            [
                around.iter().map(|p| p[0]).sum::<f64>() / count,
                around.iter().map(|p| p[1]).sum::<f64>() / count,
            ]
        };
        // Two new beads with the same neighbours must not start at one point.
        let angle = order as f64 * 2.4;
        positions[i] = [base[0] + 0.003 * angle.cos(), base[1] + 0.003 * angle.sin()];
    }
    force(&mut positions, near, &new, ADD_STEPS, ADD_TEMP);
    positions
}

/// A sparse vector: the term numbers in ascending order, with the weights.
type Vector = Vec<(u32, f64)>;

fn tokens(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|word| word.chars().count() >= 3)
        .filter(|word| word.chars().next().is_some_and(char::is_alphabetic))
        .map(str::to_lowercase)
        .filter(|word| !STOP_WORDS.contains(&word.as_str()))
}

/// The TF-IDF vectors of the texts, each with the length 1. A term must be
/// in 2 or more texts and in at most half of the texts.
fn vectors(docs: &[MapDoc]) -> Vec<Vector> {
    let n = docs.len();
    let counts: Vec<BTreeMap<String, usize>> = docs
        .iter()
        .map(|doc| {
            let mut count = BTreeMap::new();
            for token in tokens(&doc.text) {
                *count.entry(token).or_insert(0) += 1;
            }
            count
        })
        .collect();
    let mut in_docs: BTreeMap<&str, usize> = BTreeMap::new();
    for count in &counts {
        for term in count.keys() {
            *in_docs.entry(term).or_insert(0) += 1;
        }
    }
    let terms: HashMap<&str, (u32, f64)> = in_docs
        .iter()
        .filter(|&(_, &df)| df >= 2 && df * 2 <= n)
        .zip(0u32..)
        .map(|((&term, &df), number)| (term, (number, (n as f64 / df as f64).ln())))
        .collect();
    counts
        .iter()
        .map(|count| {
            let mut vector: Vector = count
                .iter()
                .filter_map(|(term, &tf)| {
                    let &(number, idf) = terms.get(term.as_str())?;
                    Some((number, (1.0 + (tf as f64).ln()) * idf))
                })
                .collect();
            vector.sort_by_key(|&(number, _)| number);
            let length = vector.iter().map(|&(_, w)| w * w).sum::<f64>().sqrt();
            if length > 0.0 {
                for (_, weight) in &mut vector {
                    *weight /= length;
                }
            }
            vector
        })
        .collect()
}

fn dot(a: &Vector, b: &Vector) -> f64 {
    let (mut i, mut j, mut sum) = (0, 0, 0.0);
    while i < a.len() && j < b.len() {
        match a[i].0.cmp(&b[j].0) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                sum += a[i].1 * b[j].1;
                i += 1;
                j += 1;
            }
        }
    }
    sum
}

/// The nearest vectors of each vector by cosine above [`MIN_COSINE`], the
/// nearest first: the position and the cosine.
fn nearest(vectors: &[Vector]) -> Vec<Vec<(usize, f64)>> {
    (0..vectors.len())
        .map(|i| {
            let mut best: Vec<(usize, f64)> = Vec::with_capacity(NEIGHBOURS + 1);
            for j in (0..vectors.len()).filter(|&j| j != i) {
                let cosine = dot(&vectors[i], &vectors[j]);
                if cosine <= MIN_COSINE {
                    continue;
                }
                let at = best.partition_point(|&(_, other)| other >= cosine);
                if at < NEIGHBOURS {
                    best.insert(at, (j, cosine));
                    best.truncate(NEIGHBOURS);
                }
            }
            best
        })
        .collect()
}

fn range(values: impl Iterator<Item = f64>) -> (f64, f64) {
    values.fold((f64::INFINITY, f64::NEG_INFINITY), |(min, max), v| {
        (min.min(v), max.max(v))
    })
}

/// The start positions of a full layout, from 0 to 1: the first two
/// principal components of the vectors. Vectors without a spread get the
/// points of a spiral.
fn start_positions(vectors: &[Vector]) -> Vec<[f64; 2]> {
    let n = vectors.len();
    let first = component(vectors, None);
    let second = component(vectors, Some(&first));
    let (min_x, max_x) = range(first.iter().copied());
    let (min_y, max_y) = range(second.iter().copied());
    if n < 3 || max_x - min_x < 1e-9 || max_y - min_y < 1e-9 {
        return (0..n)
            .map(|i| {
                let radius = 0.4 * ((i as f64 + 0.5) / n as f64).sqrt();
                let angle = i as f64 * 2.4;
                [0.5 + radius * angle.cos(), 0.5 + radius * angle.sin()]
            })
            .collect();
    }
    first
        .iter()
        .zip(&second)
        .map(|(&x, &y)| [(x - min_x) / (max_x - min_x), (y - min_y) / (max_y - min_y)])
        .collect()
}

/// The scores of the vectors on a principal component, by power iteration
/// on the centred vectors. `other` is a component that the result must not
/// repeat.
fn component(vectors: &[Vector], other: Option<&[f64]>) -> Vec<f64> {
    let n = vectors.len();
    let terms = vectors
        .iter()
        .flat_map(|v| v.iter().map(|&(t, _)| t as usize + 1))
        .max()
        .unwrap_or(0);
    let mut mean = vec![0.0; terms];
    for vector in vectors {
        for &(term, weight) in vector {
            mean[term as usize] += weight / n as f64;
        }
    }
    // A fixed start, so that the same beads give the same map.
    let mut scores: Vec<f64> = (0..n)
        .map(|i| ((i * 7919 + 13) % 1000) as f64 / 1000.0 - 0.5)
        .collect();
    for _ in 0..PCA_STEPS {
        let sum: f64 = scores.iter().sum();
        let mut axis: Vec<f64> = mean.iter().map(|m| -m * sum).collect();
        for (vector, score) in vectors.iter().zip(&scores) {
            for &(term, weight) in vector {
                axis[term as usize] += weight * score;
            }
        }
        let offset: f64 = mean.iter().zip(&axis).map(|(m, a)| m * a).sum();
        let mut next: Vec<f64> = vectors
            .iter()
            .map(|v| v.iter().map(|&(t, w)| w * axis[t as usize]).sum::<f64>() - offset)
            .collect();
        if let Some(other) = other {
            let length: f64 = other.iter().map(|o| o * o).sum();
            if length > 0.0 {
                let share = next.iter().zip(other).map(|(a, b)| a * b).sum::<f64>() / length;
                for (value, o) in next.iter_mut().zip(other) {
                    *value -= share * o;
                }
            }
        }
        let length = next.iter().map(|v| v * v).sum::<f64>().sqrt();
        if length < 1e-12 {
            return vec![0.0; n];
        }
        scores = next.into_iter().map(|v| v / length).collect();
    }
    scores
}

/// Moves the points `free` for `steps` steps. All points push each other
/// away, a link pulls its two points together, and a weak force pulls each
/// point to the centre. The step length falls from `temp` to almost 0.
fn force(
    positions: &mut [[f64; 2]],
    near: &[Vec<(usize, f64)>],
    free: &[usize],
    steps: usize,
    temp: f64,
) {
    let n = positions.len();
    if n < 2 || free.is_empty() {
        return;
    }
    let mut links: Vec<Vec<(usize, f64)>> = vec![Vec::new(); n];
    for (i, list) in near.iter().enumerate() {
        for &(j, cosine) in list {
            if !links[i].iter().any(|&(other, _)| other == j) {
                links[i].push((j, cosine));
                links[j].push((i, cosine));
            }
        }
    }
    let spread = 1.0 / n as f64;
    let mut moves = vec![[0.0; 2]; free.len()];
    for step in 0..steps {
        let limit = temp * (1.0 - step as f64 / steps as f64) + 0.001;
        for (slot, &i) in moves.iter_mut().zip(free) {
            let [x, y] = positions[i];
            let mut push = [(0.5 - x) * GRAVITY, (0.5 - y) * GRAVITY];
            for (j, other) in positions.iter().enumerate() {
                if j == i {
                    continue;
                }
                let (dx, dy) = (x - other[0], y - other[1]);
                let scale = spread / (dx * dx + dy * dy).max(1e-12);
                push[0] += dx * scale;
                push[1] += dy * scale;
            }
            for &(j, cosine) in &links[i] {
                let weight = LINK_GAIN * cosine;
                push[0] -= (x - positions[j][0]) * weight;
                push[1] -= (y - positions[j][1]) * weight;
            }
            *slot = push;
        }
        for (push, &i) in moves.iter().zip(free) {
            let length = push[0].hypot(push[1]).max(1e-12);
            let step = length.min(limit) / length;
            positions[i][0] += push[0] * step;
            positions[i][1] += push[1] * step;
        }
    }
}

/// The map file of one workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeadMapFile {
    path: PathBuf,
}

impl BeadMapFile {
    /// Makes the map file for an explicit path.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Makes the map file of a workspace: `<data>/projects/<hash>/map.json`.
    pub fn for_workspace(paths: &Paths, workspace: &Path) -> Self {
        Self::new(paths.bead_map_file(workspace))
    }

    /// Reads the stored map. A missing file gives `None`. A file that `bdm`
    /// cannot read or parse also gives `None`, with a log warning.
    pub fn load(&self) -> Option<StoredMap> {
        let bytes = match read_optional(&self.path) {
            Ok(bytes) => bytes?,
            Err(err) => {
                tracing::warn!(%err, "bdm ignores the map file");
                return None;
            }
        };
        match serde_json::from_slice(&bytes) {
            Ok(map) => Some(map),
            Err(err) => {
                tracing::warn!(%err, path = %self.path.display(), "bdm ignores the map file");
                None
            }
        }
    }

    /// Writes the stored map atomically. It creates the parent directories.
    pub fn save(&self, map: &StoredMap) -> Result<()> {
        let mut bytes = serde_json::to_vec(map).map_err(|source| CoreError::Json {
            path: self.path.clone(),
            source,
        })?;
        bytes.push(b'\n');
        atomic_write(&self.path, &bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(id: &str, text: &str) -> MapDoc {
        MapDoc {
            id: BeadId::new(id),
            text: text.to_owned(),
            created_at: DateTime::UNIX_EPOCH,
        }
    }

    /// Three subjects with four beads each.
    fn docs() -> Vec<MapDoc> {
        let subjects = [
            ("s", "sandbox agent deny network socket seatbelt"),
            ("p", "pull request review merge branch checks"),
            ("k", "keyboard shortcut focus pane scroll mouse"),
        ];
        let mut docs = Vec::new();
        for (prefix, words) in subjects {
            let words: Vec<&str> = words.split(' ').collect();
            for i in 0..4 {
                let text: Vec<&str> = (0..4).map(|j| words[(i + j) % words.len()]).collect();
                docs.push(doc(&format!("{prefix}{i}"), &text.join(" ")));
            }
        }
        docs
    }

    fn distance(map: &BeadMap, a: &str, b: &str) -> f64 {
        let point = |id: &str| map.points.iter().find(|p| p.id.as_str() == id).unwrap();
        let (a, b) = (point(a), point(b));
        (a.x - b.x).hypot(a.y - b.y)
    }

    #[test]
    fn tokens_drop_short_words_stop_words_and_numbers() {
        let words: Vec<String> =
            tokens("The Sandbox of bd-12 uses 42 git_hooks, Überall").collect();
        assert_eq!(words, ["sandbox", "git_hooks", "überall"]);
    }

    #[test]
    fn nearest_beads_have_the_same_subject() {
        let (_, map) = layout(&docs(), None, false);
        for point in &map.points {
            assert!(!point.near.is_empty(), "{} has no near bead", point.id);
            for (near, cosine) in &point.near {
                assert_eq!(near.as_str()[..1], point.id.as_str()[..1]);
                assert!(*cosine > MIN_COSINE && *cosine <= 1.0 + 1e-9);
            }
        }
    }

    #[test]
    fn beads_of_one_subject_are_near_each_other_on_the_map() {
        let (_, map) = layout(&docs(), None, false);
        for point in &map.points {
            assert!((0.0..=1.0).contains(&point.x) && (0.0..=1.0).contains(&point.y));
        }
        let same = distance(&map, "s0", "s1").max(distance(&map, "p0", "p1"));
        let other = distance(&map, "s0", "p0").min(distance(&map, "s0", "k0"));
        assert!(same < other, "same subject {same}, other subject {other}");
    }

    #[test]
    fn the_same_beads_give_the_same_map() {
        assert_eq!(layout(&docs(), None, false), layout(&docs(), None, false));
    }

    #[test]
    fn a_new_bead_moves_no_other_bead_and_goes_to_its_subject() {
        let mut docs = docs();
        let (stored, before) = layout(&docs, None, false);
        docs.push(doc("s9", "sandbox agent deny network"));
        let (after_stored, after) = layout(&docs, Some(&stored), false);
        assert_eq!(after_stored.bounds, stored.bounds);
        for point in &before.points {
            let now = after.points.iter().find(|p| p.id == point.id).unwrap();
            assert_eq!((now.x, now.y), (point.x, point.y), "{} moved", point.id);
        }
        assert!(distance(&after, "s9", "s0") < distance(&after, "s9", "p0"));
        assert!(distance(&after, "s9", "s0") > 0.0);
    }

    #[test]
    fn a_fresh_layout_ignores_the_stored_positions() {
        let docs = docs();
        let (mut stored, first) = layout(&docs, None, false);
        for point in stored.points.values_mut() {
            *point = [0.5, 0.5];
        }
        let (_, kept) = layout(&docs, Some(&stored), false);
        assert!(distance(&kept, "s0", "p0") == 0.0);
        let (_, fresh) = layout(&docs, Some(&stored), true);
        assert_eq!(fresh, first);
    }

    #[test]
    fn a_stored_map_of_few_beads_gives_a_new_layout() {
        let docs = docs();
        let (stored, _) = layout(&docs[..2], None, false);
        let (_, map) = layout(&docs, Some(&stored), false);
        assert_eq!(map, layout(&docs, None, false).1);
    }

    #[test]
    fn a_removed_bead_leaves_the_stored_map() {
        let docs = docs();
        let (stored, _) = layout(&docs, None, false);
        let (stored, map) = layout(&docs[1..], Some(&stored), false);
        assert_eq!(stored.points.len(), docs.len() - 1);
        assert_eq!(map.points.len(), docs.len() - 1);
    }

    #[test]
    fn small_and_empty_inputs_give_a_map() {
        assert!(layout(&[], None, false).1.points.is_empty());
        let one = [doc("a", "one bead only")];
        assert_eq!(layout(&one, None, false).1.points.len(), 1);
        // Texts without a shared term have no principal component.
        let apart = [doc("a", "alpha"), doc("b", "beta"), doc("c", "gamma")];
        let (_, map) = layout(&apart, None, false);
        assert!(distance(&map, "a", "b") > 0.0 && distance(&map, "b", "c") > 0.0);
    }

    #[test]
    fn save_then_load_gives_the_same_map() {
        let dir = tempfile::tempdir().unwrap();
        let file = BeadMapFile::new(dir.path().join("projects/abc/map.json"));
        assert_eq!(file.load(), None);
        let (stored, _) = layout(&docs(), None, false);
        file.save(&stored).unwrap();
        assert_eq!(file.load(), Some(stored));
        std::fs::write(dir.path().join("projects/abc/map.json"), "not json").unwrap();
        assert_eq!(file.load(), None);
    }
}
