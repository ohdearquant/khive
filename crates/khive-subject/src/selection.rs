use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::{extract::index_declarations, ExtractError, RawDecl, TaxonomyConfig};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectionPolicy {
    pub minimum_in_degree: usize,
    pub excluded_disciplines: BTreeSet<String>,
    pub discipline_caps: BTreeMap<String, usize>,
}

impl SelectionPolicy {
    /// The formal Subject threshold, tooling exclusions, and CategoryTheory cap.
    pub fn formal_math() -> Self {
        Self {
            minimum_in_degree: 3,
            excluded_disciplines: [
                "Tactic",
                "Util",
                "Deprecated",
                "Lean",
                "Mathport",
                "Testing",
                "Std",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            discipline_caps: BTreeMap::from([("CategoryTheory".to_owned(), 3_000)]),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectedDeclaration<'a> {
    pub declaration: &'a RawDecl,
    pub discipline: &'a str,
    pub subdiscipline: Option<&'a str>,
    pub in_degree: usize,
}

/// Select documented or sufficiently referenced declarations in original corpus order.
///
/// Distinct incoming references from other in-corpus declarations count before selection.
/// Module paths supply the labels. Records without a discipline segment are skipped, and an
/// absent subdiscipline remains unset. A discipline cap keeps the highest in-degree records
/// first and breaks ties in declaration-name order.
pub fn select_declarations<'a>(
    declarations: &'a [RawDecl],
    taxonomy: &TaxonomyConfig,
    policy: &SelectionPolicy,
) -> Result<Vec<SelectedDeclaration<'a>>, ExtractError> {
    let corpus = index_declarations(declarations)?;
    let mut in_degrees = vec![0; declarations.len()];
    let mut seen = HashSet::new();
    for (source, declaration) in declarations.iter().enumerate() {
        seen.clear();
        for reference in &declaration.refs {
            if let Some(&target) = corpus.get(reference.as_str()) {
                if target != source && seen.insert(target) {
                    in_degrees[target] += 1;
                }
            }
        }
    }

    let mut selected = Vec::new();
    for (index, declaration) in declarations.iter().enumerate() {
        let Some(discipline) = declaration
            .module
            .split(taxonomy.separator)
            .nth(taxonomy.discipline_segment)
            .filter(|segment| !segment.is_empty())
        else {
            continue;
        };
        if policy.excluded_disciplines.contains(discipline)
            || (in_degrees[index] < policy.minimum_in_degree
                && !declaration
                    .doc
                    .as_deref()
                    .is_some_and(|doc| !doc.trim().is_empty()))
        {
            continue;
        }
        selected.push(SelectedDeclaration {
            declaration,
            discipline,
            subdiscipline: declaration
                .module
                .split(taxonomy.separator)
                .nth(taxonomy.subdiscipline_segment)
                .filter(|segment| !segment.is_empty()),
            in_degree: in_degrees[index],
        });
    }

    let mut capped = BTreeMap::<&str, Vec<usize>>::new();
    for (index, declaration) in selected.iter().enumerate() {
        if policy.discipline_caps.contains_key(declaration.discipline) {
            capped
                .entry(declaration.discipline)
                .or_default()
                .push(index);
        }
    }
    let mut keep = vec![true; selected.len()];
    for (discipline, mut indices) in capped {
        let cap = policy.discipline_caps[discipline];
        if indices.len() <= cap {
            continue;
        }
        indices.sort_unstable_by(|&left, &right| {
            selected[right]
                .in_degree
                .cmp(&selected[left].in_degree)
                .then_with(|| {
                    selected[left]
                        .declaration
                        .name
                        .cmp(&selected[right].declaration.name)
                })
        });
        for index in indices.into_iter().skip(cap) {
            keep[index] = false;
        }
    }
    Ok(selected
        .into_iter()
        .zip(keep)
        .filter_map(|(declaration, keep)| keep.then_some(declaration))
        .collect())
}
