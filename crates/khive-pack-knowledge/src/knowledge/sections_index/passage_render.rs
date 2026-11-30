use std::future::Future;

/// Authored sections have no stored offsets. Only an unambiguous match in
/// the canonical atom can supply a section heading for a source range.
pub(crate) struct SectionSource {
    pub heading: String,
    pub content: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RenderedPassage {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

#[derive(Clone, Copy)]
struct LocatedSection<'a> {
    start: usize,
    end: usize,
    heading: &'a str,
}

fn locate_sections<'a>(
    content: &str,
    sections: &'a [SectionSource],
    mut scan_bytes_left: usize,
) -> Option<Vec<LocatedSection<'a>>> {
    let mut located = Vec::new();
    for section in sections {
        let body = section.content.as_str();
        if body.is_empty() || body.len() > content.len() {
            continue;
        }
        // Each search can inspect the entire atom. Charge before searching;
        // an exhausted budget must not leave a partly selected heading map.
        scan_bytes_left = scan_bytes_left.checked_sub(content.len())?;
        let Some(start) = content.find(body) else {
            continue;
        };
        scan_bytes_left = scan_bytes_left.checked_sub(content.len())?;
        // rfind also detects overlapping occurrences such as "aa" in "aaa".
        if content.rfind(body) == Some(start) {
            located.push(LocatedSection {
                start,
                end: start + body.len(),
                heading: &section.heading,
            });
        }
    }
    located.sort_unstable_by_key(|section| (section.start, section.end));

    let mut verified = Vec::new();
    let mut i = 0;
    while i < located.len() {
        let first = located[i];
        let mut end = first.end;
        let mut next = i + 1;
        while next < located.len() && located[next].start < end {
            end = end.max(located[next].end);
            next += 1;
        }
        if next == i + 1 {
            verified.push(first);
        }
        i = next;
    }
    Some(verified)
}

fn render(breadcrumb: &str, source: &str) -> String {
    if breadcrumb.is_empty() {
        source.to_owned()
    } else {
        format!("{breadcrumb}\n\n{source}")
    }
}

fn preferred_paragraph_end(fitting: &str) -> Option<usize> {
    // Keep a break in the final quarter of the verified window. Include
    // its delimiters in the source range so whitespace is never discarded.
    let earliest = fitting.len() - fitting.len() / 4;
    ["\n\n", "\r\n\r\n"]
        .into_iter()
        .filter_map(|separator| fitting.rfind(separator).map(|at| at + separator.len()))
        .filter(|end| *end >= earliest && *end < fitting.len())
        .max()
}

enum FitError<E> {
    Unavailable,
    Tokenizer(E),
}

// Per-parent construction limits. These bound optional derived work;
// canonical atom writes and the ordinary vector path do not use them.
const MAX_PASSAGES: usize = 8_192;
const MAX_TOKENIZER_CALLS: usize = 131_072;
const MAX_COUNTED_BYTES: usize = 512 * 1024 * 1024;
const MAX_SECTION_SCAN_BYTES: usize = 512 * 1024 * 1024;

struct Window<F> {
    bytes: usize,
    tokens: usize,
    count_tokens: F,
    passages_left: usize,
    calls_left: usize,
    counted_bytes_left: usize,
}

impl<F, Fut, E> Window<F>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<Option<usize>, E>>,
{
    async fn fits(&mut self, breadcrumb: &str, source: &str) -> Result<bool, FitError<E>> {
        let size = breadcrumb.len() + if breadcrumb.is_empty() { 0 } else { 2 } + source.len();
        debug_assert!(size <= self.bytes);
        self.calls_left = self
            .calls_left
            .checked_sub(1)
            .ok_or(FitError::Unavailable)?;
        self.counted_bytes_left = self
            .counted_bytes_left
            .checked_sub(size)
            .ok_or(FitError::Unavailable)?;
        let text = render(breadcrumb, source);
        let count = (self.count_tokens)(text)
            .await
            .map_err(FitError::Tokenizer)?
            .ok_or(FitError::Unavailable)?;
        Ok(count <= self.tokens)
    }

    // The first scalar fits and the upper endpoint does not. Bisection
    // bounds the number of tokenizer calls. Token counts need not be
    // monotonic: retain only an endpoint whose complete render was counted.
    async fn fitting_prefix(
        &mut self,
        breadcrumb: &str,
        source: &str,
        mut low: usize,
        mut high: usize,
    ) -> Result<usize, FitError<E>> {
        while low < high {
            let mid = source
                .floor_char_boundary(low + (high - low) / 2)
                .max(source.ceil_char_boundary(low + 1));
            if mid == high {
                break;
            }
            if self.fits(breadcrumb, &source[..mid]).await? {
                low = mid;
            } else {
                high = mid;
            }
        }
        Ok(low)
    }

    async fn next_passage(
        &mut self,
        source: &str,
        full_breadcrumb: &str,
    ) -> Result<(usize, String), FitError<E>> {
        let first = source
            .chars()
            .next()
            .ok_or(FitError::Unavailable)?
            .len_utf8();
        let mut breadcrumb = &full_breadcrumb[..full_breadcrumb.floor_char_boundary(self.bytes)];
        loop {
            let overhead = if breadcrumb.is_empty() {
                0
            } else {
                breadcrumb.len() + 2
            };
            let end = source.floor_char_boundary(self.bytes.saturating_sub(overhead));
            if end >= first {
                let fitting = if self.fits(breadcrumb, &source[..end]).await? {
                    Some(end)
                } else if end > first && self.fits(breadcrumb, &source[..first]).await? {
                    Some(self.fitting_prefix(breadcrumb, source, first, end).await?)
                } else {
                    None
                };
                if let Some(mut fitting) = fitting {
                    if fitting < source.len() {
                        if let Some(preferred) = preferred_paragraph_end(&source[..fitting]) {
                            // A shorter string can tokenize differently at its end.
                            if self.fits(breadcrumb, &source[..preferred]).await? {
                                fitting = preferred;
                            }
                        }
                    }
                    return Ok((fitting, render(breadcrumb, &source[..fitting])));
                }
            }
            if breadcrumb.is_empty() {
                return Err(FitError::Unavailable);
            }
            breadcrumb = &breadcrumb[..breadcrumb.floor_char_boundary(breadcrumb.len() / 2)];
        }
    }

    async fn append_segment(
        &mut self,
        out: &mut Vec<RenderedPassage>,
        content: &str,
        mut start: usize,
        end: usize,
        breadcrumb: &str,
    ) -> Result<(), FitError<E>> {
        while start < end {
            self.passages_left = self
                .passages_left
                .checked_sub(1)
                .ok_or(FitError::Unavailable)?;
            let (length, text) = self.next_passage(&content[start..end], breadcrumb).await?;
            let next = start + length;
            out.push(RenderedPassage {
                start,
                end: next,
                text,
            });
            start = next;
        }
        Ok(())
    }

    async fn partition(
        &mut self,
        content: &str,
        atom_name: &str,
        sections: &[SectionSource],
    ) -> Result<Vec<RenderedPassage>, FitError<E>> {
        let mut result = Vec::new();
        let mut start = 0;
        for section in locate_sections(content, sections, MAX_SECTION_SCAN_BYTES)
            .ok_or(FitError::Unavailable)?
        {
            self.append_segment(&mut result, content, start, section.start, atom_name)
                .await?;
            let breadcrumb = match (atom_name.is_empty(), section.heading.is_empty()) {
                (false, false) => format!("{atom_name}\n{}", section.heading),
                (true, _) => section.heading.to_owned(),
                _ => atom_name.to_owned(),
            };
            self.append_segment(
                &mut result,
                content,
                section.start,
                section.end,
                &breadcrumb,
            )
            .await?;
            start = section.end;
        }
        self.append_segment(&mut result, content, start, content.len(), atom_name)
            .await?;
        Ok(result)
    }
}

/// Partition a long atom after the ordinary input has failed its fit check.
/// `count_tokens` counts the untruncated, complete input under the provider's
/// Passage role, including special tokens. `text` is the exact runtime input
/// to submit to that same provider and role. An unverifiable fit returns
/// `Ok(None)`; tokenizer errors propagate without publishing partial coverage.
pub(crate) async fn render_passages<F, Fut, E>(
    content: &str,
    atom_name: &str,
    sections: &[SectionSource],
    byte_limit: usize,
    token_limit: usize,
    count_tokens: F,
) -> Result<Option<Vec<RenderedPassage>>, E>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<Option<usize>, E>>,
{
    if content.is_empty()
        || token_limit == 0
        || content.len() > byte_limit.saturating_mul(MAX_PASSAGES)
    {
        return Ok(None);
    }
    let mut window = Window {
        bytes: byte_limit,
        tokens: token_limit,
        count_tokens,
        passages_left: MAX_PASSAGES,
        calls_left: MAX_TOKENIZER_CALLS,
        counted_bytes_left: MAX_COUNTED_BYTES,
    };
    match window.partition(content, atom_name, sections).await {
        Ok(passages) => Ok(Some(passages)),
        Err(FitError::Unavailable) => Ok(None),
        Err(FitError::Tokenizer(error)) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::convert::Infallible;
    use std::future::{ready, Ready};

    fn counted(value: Option<usize>) -> Ready<Result<Option<usize>, Infallible>> {
        ready(Ok(value))
    }

    fn section(heading: &str, content: &str) -> SectionSource {
        SectionSource {
            heading: heading.into(),
            content: content.into(),
        }
    }

    fn check_coverage(source: &str, passages: &[RenderedPassage]) {
        let mut start = 0;
        for passage in passages {
            assert_eq!(passage.start, start);
            assert!(passage.end > start);
            assert!(passage.text.ends_with(&source[start..passage.end]));
            start = passage.end;
        }
        assert_eq!(start, source.len());
    }

    #[tokio::test]
    async fn utf8_ranges_keep_repeated_text_at_distinct_offsets() {
        let source = "éééééé";
        let passages = render_passages(source, "", &[section("ambiguous", "éé")], 5, 3, |text| {
            counted(Some(1 + text.chars().count()))
        })
        .await
        .unwrap()
        .unwrap();
        check_coverage(source, &passages);
        assert_eq!(
            passages
                .iter()
                .map(|p| (p.start, p.end, p.text.as_str()))
                .collect::<Vec<_>>(),
            [(0, 4, "éé"), (4, 8, "éé"), (8, 12, "éé")]
        );
    }

    #[tokio::test]
    async fn unique_sections_label_only_their_own_bytes_and_leave_gaps_covered() {
        let source = "first: body; tail";
        let sections = [section("verified", "body"), section("absent", "off-page")];
        let passages = render_passages(source, "Atom", &sections, 64, 64, |text| {
            counted(Some(text.len() + 1))
        })
        .await
        .unwrap()
        .unwrap();
        check_coverage(source, &passages);
        assert_eq!(
            passages.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(),
            [
                "Atom\n\nfirst: ",
                "Atom\nverified\n\nbody",
                "Atom\n\n; tail"
            ]
        );
        let overlapping = [section("left", "first: body"), section("right", "body;")];
        assert!(
            locate_sections(source, &overlapping, MAX_SECTION_SCAN_BYTES)
                .unwrap()
                .is_empty()
        );
        assert!(locate_sections(source, &sections, source.len()).is_none());
    }

    #[tokio::test]
    async fn paragraph_preference_is_token_checked_and_source_whitespace_is_preserved() {
        let source = "abcdef\n\nghijkl";
        let count = |text: String| counted(Some(text.len() + 1));
        let passages = render_passages(source, "", &[], 9, 10, count)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(passages[0].text, "abcdef\n\n");
        check_coverage(source, &passages);
        let nonmonotonic = |text: String| {
            counted(Some(if text.ends_with("\n\n") {
                99
            } else {
                text.len() + 1
            }))
        };
        let passages = render_passages(source, "", &[], 9, 10, nonmonotonic)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(passages[0].text, "abcdef\n\ng");
        check_coverage(source, &passages);
    }

    #[tokio::test]
    async fn trims_a_long_breadcrumb_and_charges_role_overhead_for_every_passage() {
        let source = "éa🙂b";
        let passages = render_passages(source, "long-atom-name", &[], 9, 6, |text| {
            counted(Some(2 + text.chars().count()))
        })
        .await
        .unwrap()
        .unwrap();
        check_coverage(source, &passages);
        assert!(passages
            .iter()
            .all(|p| p.text.len() <= 9 && 2 + p.text.chars().count() <= 6));
    }

    #[tokio::test]
    async fn missing_counts_or_unfittable_scalar_discard_all_partial_coverage() {
        let missing = render_passages("ab", "", &[], 1, 4, |text| {
            counted((text != "b").then_some(1))
        })
        .await;
        assert!(missing.unwrap().is_none());
        let too_wide = render_passages("a🙂", "", &[], 3, 4, |_| counted(Some(1))).await;
        assert!(too_wide.unwrap().is_none());
        let role_alone_overflows = render_passages("a", "", &[], 4, 1, |_| counted(Some(2))).await;
        assert!(role_alone_overflows.unwrap().is_none());

        let error = render_passages("ab", "", &[], 1, 4, |text| {
            ready(if text == "b" {
                Err("tokenizer error")
            } else {
                Ok(Some(1))
            })
        })
        .await;
        assert_eq!(error, Err("tokenizer error"));
    }

    #[tokio::test]
    async fn overlong_verified_section_keeps_its_heading_and_reserves_role_tokens_per_window() {
        let source = "abcdefgh";
        let sections = [section("H", source)];
        let passages = render_passages(source, "A", &sections, 64, 9, |text| {
            counted(Some(2 + text.len()))
        })
        .await
        .unwrap()
        .unwrap();
        check_coverage(source, &passages);
        assert_eq!(
            passages.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(),
            ["A\nH\n\nab", "A\nH\n\ncd", "A\nH\n\nef", "A\nH\n\ngh"]
        );
    }

    #[tokio::test]
    async fn exhausting_any_work_budget_discards_the_whole_plan() {
        for (rows, calls, bytes) in [(1, 9, 9), (9, 1, 9), (9, 9, 1)] {
            let mut observed = 0;
            let mut window = Window {
                bytes: 1,
                tokens: 8,
                passages_left: rows,
                calls_left: calls,
                counted_bytes_left: bytes,
                count_tokens: |text: String| {
                    observed += 1;
                    counted(Some(text.len()))
                },
            };
            assert!(matches!(
                window.partition("ab", "", &[]).await,
                Err(FitError::Unavailable)
            ));
            assert_eq!(observed, 1);
        }
    }
}
