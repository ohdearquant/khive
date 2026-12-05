//! Taxonomy layout over selected declarations, with no storage or embedding dependency.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::SelectedDeclaration;

type Point = [f64; 2];
type PairCounts = BTreeMap<(usize, usize), usize>;

const GOLDEN_ANGLE: f64 = 2.399_963_229_728_653;
const PRECISION: f64 = 1e-12;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TaxonomyLayout {
    pub positions: BTreeMap<String, [f64; 2]>,
    pub discipline_centroids: BTreeMap<String, [f64; 2]>,
    discipline_indices: BTreeMap<String, usize>,
    cross_references: PairCounts,
}

impl TaxonomyLayout {
    /// Undirected count of distinct cross-discipline references between selected declarations.
    /// Missing and same-discipline pairs have count zero.
    pub fn affinity(&self, left: &str, right: &str) -> usize {
        self.discipline_indices
            .get(left)
            .zip(self.discipline_indices.get(right))
            .and_then(|(&left, &right)| self.cross_references.get(&ordered_pair(left, right)))
            .copied()
            .unwrap_or_default()
    }

    /// Measure legibility for up to `sample_size` evenly spaced declarations in name order.
    /// Supply the selection used to construct this layout. Each sample compares with all placed
    /// declarations, and the score is computed on demand.
    pub fn silhouette(
        &self,
        selected: &[SelectedDeclaration<'_>],
        sample_size: usize,
    ) -> Option<f64> {
        if sample_size == 0 || self.discipline_centroids.len() < 2 {
            return None;
        }
        let mut placed: Vec<_> = selected
            .iter()
            .filter_map(|member| {
                let name = member.declaration.name.as_str();
                self.positions
                    .get(name)
                    .map(|&point| (name, member.discipline, point))
            })
            .collect();
        if placed.is_empty() {
            return None;
        }
        placed.sort_unstable_by_key(|&(name, _, _)| name);
        let stride = placed.len().div_ceil(sample_size);
        let mut sum = 0.0;
        let mut samples = 0;
        for &(name, discipline, point) in placed.iter().step_by(stride) {
            let mut distances: BTreeMap<&str, (f64, usize)> = BTreeMap::new();
            for &(other, group, position) in &placed {
                if other != name {
                    let (total, count) = distances.entry(group).or_default();
                    *total += length(difference(point, position));
                    *count += 1;
                }
            }
            samples += 1;
            if let Some((within, count)) = distances.remove(discipline) {
                let within = within / count as f64;
                let nearest = distances
                    .into_values()
                    .map(|(total, count)| total / count as f64)
                    .reduce(f64::min);
                if let Some(nearest) = nearest {
                    let scale = nearest.max(within);
                    if scale > PRECISION {
                        sum += (nearest - within) / scale;
                    }
                }
            }
            // A singleton discipline contributes zero.
        }
        Some(sum / samples as f64)
    }
}

/// Place selected declarations using classical MDS, non-overlapping discipline
/// territories, and phyllotaxis within each territory.
///
/// Each within-territory subdiscipline center and its declarations follow the
/// golden angle. High in-degree reduces a declaration's scatter around its
/// subdiscipline center. The final isotropic scale fits the positions and
/// discipline centers within [-100, 100].
pub fn layout_taxonomy(selected: &[SelectedDeclaration<'_>]) -> TaxonomyLayout {
    if selected.is_empty() {
        return TaxonomyLayout::default();
    }
    let discipline_indices: BTreeMap<_, _> = selected
        .iter()
        .map(|member| member.discipline)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .enumerate()
        .map(|(index, discipline)| (discipline.to_owned(), index))
        .collect();

    let mut groups = vec![BTreeMap::<_, Vec<_>>::new(); discipline_indices.len()];
    let mut declaration_discipline = HashMap::with_capacity(selected.len());
    for member in selected {
        let discipline = discipline_indices[member.discipline];
        groups[discipline]
            .entry(member.subdiscipline)
            .or_default()
            .push(member);
        declaration_discipline.insert(member.declaration.name.as_str(), discipline);
    }

    let mut cross_references = PairCounts::new();
    let mut seen = HashSet::new();
    for member in selected {
        let start = discipline_indices[member.discipline];
        seen.clear();
        for reference in &member.declaration.refs {
            if let Some(&end) = declaration_discipline.get(reference.as_str()) {
                if end != start && seen.insert(reference.as_str()) {
                    *cross_references
                        .entry(ordered_pair(start, end))
                        .or_default() += 1;
                }
            }
        }
    }

    let radii: Vec<_> = groups
        .iter()
        .map(|groups| (groups.values().map(Vec::len).sum::<usize>() as f64).sqrt())
        .collect();
    let mut centers = discipline_centers(&cross_references, &radii);
    let mut positions = BTreeMap::new();
    for (index, group) in groups.iter_mut().enumerate() {
        let subgroups = group.len() as f64;
        for (sub_index, members) in group.values_mut().enumerate() {
            let subcenter = translated(
                centers[index],
                polar(
                    0.4 * radii[index] * phase_radius(sub_index, subgroups),
                    sub_index,
                ),
            );
            members.sort_unstable_by_key(|member| {
                (
                    std::cmp::Reverse(member.in_degree),
                    member.declaration.name.as_str(),
                )
            });
            let count = members.len() as f64;
            for (member_index, member) in members.iter().enumerate() {
                let weight = 1.0 + (member.in_degree as f64).ln_1p();
                let scatter = 0.15 * radii[index] * phase_radius(member_index, count) / weight;
                positions.insert(
                    member.declaration.name.clone(),
                    translated(subcenter, polar(scatter, member_index)),
                );
            }
        }
    }
    normalize(&mut positions, &mut centers);
    let discipline_centroids = discipline_indices
        .iter()
        .map(|(discipline, &index)| (discipline.clone(), centers[index]))
        .collect();
    TaxonomyLayout {
        positions,
        discipline_centroids,
        discipline_indices,
        cross_references,
    }
}

fn ordered_pair(left: usize, right: usize) -> (usize, usize) {
    (left.min(right), left.max(right))
}

/// Classical MDS uses the leading eigenpairs of -0.5 J D² J, with J centering.
/// Missing affinities have distance 1. A present affinity c has distance
/// 1 / (1 + c / max_count), so stronger affinities bring disciplines closer.
/// On centered vectors the equal-distance part is an identity term and the
/// measured affinities are sparse corrections.
fn discipline_centers(counts: &PairCounts, radii: &[f64]) -> Vec<Point> {
    let n = radii.len();
    if n == 1 {
        return vec![[0.0, 0.0]];
    }
    let max_count = counts.values().copied().max().unwrap_or(1) as f64;
    let mut row_weights = vec![0.0; n];
    let corrections: Vec<_> = counts
        .iter()
        .map(|(&(left, right), &count)| {
            let distance = 1.0 / (1.0 + count as f64 / max_count);
            let weight = (1.0 - distance * distance) / 2.0;
            row_weights[left] += weight;
            row_weights[right] += weight;
            (left, right, weight)
        })
        .collect();
    let shift = row_weights.into_iter().fold(0.0, f64::max);
    let mut centers = vec![[0.0, 0.0]; n];
    let mut directions = Vec::new();
    let spread = radii.iter().copied().fold(0.0, f64::max) * (n as f64).sqrt() * 2.0;
    for axis in 0..2.min(n - 1) {
        let mut vector: Vec<_> = (0..n)
            .map(|index| {
                let angle = GOLDEN_ANGLE * index as f64;
                if axis == 0 {
                    angle.cos()
                } else {
                    angle.sin()
                }
            })
            .collect();
        if !unit_centered(&mut vector, &directions) {
            break;
        }
        for _ in 0..128 {
            let mut next = multiply_gram(&corrections, &vector);
            for (next, old) in next.iter_mut().zip(&vector) {
                *next += shift * old;
            }
            if !unit_centered(&mut next, &directions) {
                break;
            }
            let converged = next.iter().zip(&vector).all(|(a, b)| (a - b).abs() < 1e-10);
            vector = next;
            if converged {
                break;
            }
        }
        let eigenvalue = dot(&vector, &multiply_gram(&corrections, &vector));
        let magnitude = eigenvalue.max(0.0).sqrt() * spread;
        for (point, &coordinate) in centers.iter_mut().zip(&vector) {
            point[axis] = magnitude * coordinate;
        }
        directions.push(vector);
    }
    pack_centers(&mut centers, radii);
    centers
}

fn multiply_gram(corrections: &[(usize, usize, f64)], vector: &[f64]) -> Vec<f64> {
    let mut result: Vec<_> = vector.iter().map(|v| v / 2.0).collect();
    for &(left, right, weight) in corrections {
        result[left] += weight * vector[right];
        result[right] += weight * vector[left];
    }
    result
}

fn unit_centered(vector: &mut [f64], prior: &[Vec<f64>]) -> bool {
    let mean = vector.iter().sum::<f64>() / vector.len() as f64;
    for value in vector.iter_mut() {
        *value -= mean;
    }
    for axis in prior {
        let overlap = dot(vector, axis);
        for (value, &component) in vector.iter_mut().zip(axis) {
            *value -= overlap * component;
        }
    }
    let norm = dot(vector, vector).sqrt();
    if norm <= PRECISION {
        return false;
    }
    for value in vector {
        *value /= norm;
    }
    true
}

fn dot(left: &[f64], right: &[f64]) -> f64 {
    left.iter().zip(right).map(|(a, b)| a * b).sum()
}

/// Shift a colliding centroid along an outward ray to the first free position.
/// Disc margins leave each member closer to its own discipline's centroid.
fn pack_centers(centers: &mut [Point], radii: &[f64]) {
    for index in 0..centers.len() {
        let center = centers[index];
        let earlier = &centers[..index];
        let clearance = |other: usize| 3.0 * radii[index].max(radii[other]);
        let Some(other) = earlier
            .iter()
            .enumerate()
            .find(|(other, point)| length(difference(center, **point)) < clearance(*other))
            .map(|(other, _)| other)
        else {
            continue;
        };
        let offset = difference(center, earlier[other]);
        let distance = length(offset);
        let direction = if distance > PRECISION {
            [offset[0] / distance, offset[1] / distance]
        } else {
            polar(1.0, index)
        };
        let mut occupied = Vec::new();
        for (other, &point) in earlier.iter().enumerate() {
            let offset = difference(center, point);
            let parallel = dot(&offset, &direction);
            let perpendicular = dot(&offset, &offset) - parallel * parallel;
            let remaining = clearance(other).powi(2) - perpendicular.max(0.0);
            if remaining >= 0.0 {
                let half = remaining.sqrt();
                occupied.push((-parallel - half, -parallel + half));
            }
        }
        occupied.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let mut shift: f64 = 0.0;
        for (start, end) in occupied {
            if start > shift {
                break;
            }
            if end >= shift {
                shift = end + 1e-8 * end.max(1.0);
            }
        }
        centers[index] = translated(center, [direction[0] * shift, direction[1] * shift]);
    }
}

fn phase_radius(index: usize, population: f64) -> f64 {
    (index as f64 / population).sqrt()
}

fn polar(radius: f64, index: usize) -> Point {
    let (sin, cos) = (index as f64 * GOLDEN_ANGLE).sin_cos();
    [radius * cos, radius * sin]
}

fn length(point: Point) -> f64 {
    point[0].hypot(point[1])
}

fn difference(left: Point, right: Point) -> Point {
    [left[0] - right[0], left[1] - right[1]]
}

fn translated(point: Point, shift: Point) -> Point {
    [point[0] + shift[0], point[1] + shift[1]]
}

fn normalize(positions: &mut BTreeMap<String, Point>, centers: &mut [Point]) {
    let mut low = [f64::INFINITY; 2];
    let mut high = [f64::NEG_INFINITY; 2];
    for point in positions.values().chain(centers.iter()) {
        for axis in 0..2 {
            low[axis] = low[axis].min(point[axis]);
            high[axis] = high[axis].max(point[axis]);
        }
    }
    let center = [(low[0] + high[0]) / 2.0, (low[1] + high[1]) / 2.0];
    let span = (high[0] - low[0]).max(high[1] - low[1]);
    let scale = if span > PRECISION { 200.0 / span } else { 1.0 };
    for point in positions.values_mut().chain(centers) {
        for axis in 0..2 {
            point[axis] = ((point[axis] - center[axis]) * scale).clamp(-100.0, 100.0);
        }
    }
}
