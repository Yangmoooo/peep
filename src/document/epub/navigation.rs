use std::cmp::Ordering;
use std::collections::HashMap;

use percent_encoding::percent_decode_str;
use scraper::node::Node;
use scraper::{Html, Selector};

use super::super::toc::{label_is_landmark, labels_compatible, semantic_key};
use super::{
    AssembledDocument, TocEntry, archive_parent, collapse_whitespace, detect_chapter_headings,
    normalise_archive_name, normalise_relative_archive_path, restricted_xml_options,
};

const USABLE_NAV_COVERAGE_PERCENT: usize = 70;
const FRAGMENT_TEXT_LOOKAHEAD_CHARS: usize = 128;
const ANCHOR_HEADING_MAX_DISTANCE_BYTES: usize = 128;

#[derive(Clone, Debug)]
pub(super) struct RawTocEntry {
    label: String,
    depth: u8,
    target: EpubTarget,
}

#[derive(Clone, Debug)]
struct EpubTarget {
    path: String,
    fragment: Option<String>,
}

#[derive(Debug, Default)]
pub(super) struct ResolvedToc {
    entries: Vec<TocEntry>,
    raw_count: usize,
}

pub(super) fn parse_nav(source: &str, nav_path: &str) -> Vec<RawTocEntry> {
    if let Ok(document) = roxmltree::Document::parse_with_options(source, restricted_xml_options())
    {
        return parse_xml_nav(&document, nav_path);
    }

    let document = Html::parse_document(source);
    let nav_selector = Selector::parse("nav").expect("static selector");
    let link_selector = Selector::parse("a[href]").expect("static selector");
    let nav = document
        .select(&nav_selector)
        .find(|element| {
            element.value().attrs().any(|(name, value)| {
                name.ends_with("type") && value.split_whitespace().any(|part| part == "toc")
            })
        })
        .or_else(|| document.select(&nav_selector).next());
    let Some(nav) = nav else {
        return Vec::new();
    };

    nav.select(&link_selector)
        .filter_map(|link| {
            let label = collapse_whitespace(&link.text().collect::<String>());
            if label.is_empty() {
                return None;
            }
            let target = parse_target(nav_path, link.value().attr("href")?)?;
            let depth = link
                .ancestors()
                .filter(|ancestor| {
                    matches!(ancestor.value(), Node::Element(element) if element.name() == "li")
                })
                .count()
                .saturating_sub(1)
                .min(u8::MAX as usize) as u8;
            Some(RawTocEntry { label, depth, target })
        })
        .collect()
}

fn parse_xml_nav(document: &roxmltree::Document<'_>, nav_path: &str) -> Vec<RawTocEntry> {
    let nav = document
        .descendants()
        .filter(|node| node.is_element() && node.tag_name().name() == "nav")
        .find(|node| {
            node.attributes().any(|attribute| {
                attribute.name().ends_with("type")
                    && attribute.value().split_whitespace().any(|part| part == "toc")
            })
        })
        .or_else(|| {
            document.descendants().find(|node| node.is_element() && node.tag_name().name() == "nav")
        });
    let Some(nav) = nav else {
        return Vec::new();
    };

    nav.descendants()
        .filter(|node| node.is_element() && node.tag_name().name() == "a")
        .filter_map(|link| {
            let label = collapse_whitespace(
                &link
                    .descendants()
                    .filter(|node| node.is_text())
                    .filter_map(|node| node.text())
                    .collect::<String>(),
            );
            if label.is_empty() {
                return None;
            }
            let target = parse_target(nav_path, link.attribute("href")?)?;
            let depth = link
                .ancestors()
                .filter(|ancestor| ancestor.is_element() && ancestor.tag_name().name() == "li")
                .count()
                .saturating_sub(1)
                .min(u8::MAX as usize) as u8;
            Some(RawTocEntry { label, depth, target })
        })
        .collect()
}

pub(super) fn parse_ncx(source: &str, ncx_path: &str) -> Vec<RawTocEntry> {
    let Ok(document) = roxmltree::Document::parse_with_options(source, restricted_xml_options())
    else {
        return Vec::new();
    };
    document
        .descendants()
        .filter(|node| node.is_element() && node.tag_name().name() == "navPoint")
        .filter_map(|point| {
            let label = point
                .descendants()
                .find(|node| node.is_element() && node.tag_name().name() == "text")?
                .text()
                .map(collapse_whitespace)?;
            if label.is_empty() {
                return None;
            }
            let href = point
                .descendants()
                .find(|node| node.is_element() && node.tag_name().name() == "content")?
                .attribute("src")?;
            let target = parse_target(ncx_path, href)?;
            let depth = point
                .ancestors()
                .filter(|node| node.is_element() && node.tag_name().name() == "navPoint")
                .count()
                .saturating_sub(1)
                .min(u8::MAX as usize) as u8;
            Some(RawTocEntry { label, depth, target })
        })
        .collect()
}

pub(super) struct NavigationIndex {
    sections_by_path: HashMap<String, usize>,
    section_headings: Vec<SemanticIndex>,
    global_headings: SemanticIndex,
    detected: Option<Vec<TocEntry>>,
    detected_global: Option<SemanticIndex>,
}

impl NavigationIndex {
    pub(super) fn new(assembled: &AssembledDocument) -> Self {
        let mut sections_by_path = HashMap::with_capacity(assembled.rendered_sections.len());
        let mut section_headings = Vec::with_capacity(assembled.rendered_sections.len());
        let mut global_items = Vec::new();
        for (index, section) in assembled.rendered_sections.iter().enumerate() {
            sections_by_path.entry(section.path.clone()).or_insert(index);
            let mut local_items = Vec::with_capacity(section.headings.len());
            for heading in &section.headings {
                let key = semantic_key(&heading.label);
                global_items.push((key.clone(), heading.offset));
                local_items.push((key, heading.offset));
            }
            section_headings.push(SemanticIndex::new(local_items));
        }
        Self {
            sections_by_path,
            section_headings,
            global_headings: SemanticIndex::new(global_items),
            detected: None,
            detected_global: None,
        }
    }

    pub(super) fn into_detected(self) -> Option<Vec<TocEntry>> { self.detected }

    fn ensure_detected(&mut self, assembled: &AssembledDocument) {
        if self.detected.is_some() {
            return;
        }
        let detected = detect_chapter_headings(&assembled.text);
        let items = detected
            .iter()
            .map(|entry| (semantic_key(entry.label()), entry.offset()))
            .collect::<Vec<_>>();
        self.detected_global = Some(SemanticIndex::new(items));
        self.detected = Some(detected);
    }
}

struct SemanticIndex {
    items: Vec<(String, usize)>,
}

impl SemanticIndex {
    fn new(mut items: Vec<(String, usize)>) -> Self {
        items.sort_by(|left, right| left.0.cmp(&right.0));
        Self { items }
    }

    fn unique_match(&self, key: &str, key_chars: usize) -> Option<usize> {
        let mut found = None;
        let mut record = |offset: usize| -> bool {
            if found.is_some() {
                return false;
            }
            found = Some(offset);
            true
        };

        let start = self.items.partition_point(|(candidate, _)| candidate.as_str() < key);
        for (candidate, offset) in &self.items[start..] {
            if candidate == key || (key_chars >= 2 && candidate.starts_with(key)) {
                if !record(*offset) {
                    return None;
                }
            } else {
                break;
            }
        }

        if key_chars > 2 {
            for (byte_end, _) in key.char_indices().skip(2) {
                let prefix = &key[..byte_end];
                let idx = self.items.partition_point(|(candidate, _)| candidate.as_str() < prefix);
                for (candidate, offset) in &self.items[idx..] {
                    if candidate == prefix {
                        if !record(*offset) {
                            return None;
                        }
                    } else {
                        break;
                    }
                }
            }
        }

        found
    }
}

pub(super) fn resolve(
    raw: Vec<RawTocEntry>,
    assembled: &AssembledDocument,
    index: &mut NavigationIndex,
) -> ResolvedToc {
    let raw_count = raw.len();
    let mut resolved = Vec::new();
    for entry in raw {
        if let Some(offset) = resolve_entry(&entry, assembled, index) {
            resolved.push(TocEntry { label: entry.label, offset, depth: entry.depth });
        }
    }

    let entries = longest_monotonic_subsequence(resolved).into_iter().fold(
        Vec::<TocEntry>::new(),
        |mut entries, entry| {
            if entries.last().is_none_or(|previous| {
                previous.offset != entry.offset || previous.depth != entry.depth
            }) {
                entries.push(entry);
            }
            entries
        },
    );
    ResolvedToc { entries, raw_count }
}

pub(super) fn choose_best(candidates: impl IntoIterator<Item = ResolvedToc>) -> Vec<TocEntry> {
    candidates
        .into_iter()
        .filter(|candidate| !candidate.entries.is_empty())
        .max_by(compare_quality)
        .map_or_else(Vec::new, |candidate| candidate.entries)
}

fn compare_quality(left: &ResolvedToc, right: &ResolvedToc) -> Ordering {
    let left_coverage = coverage(left);
    let right_coverage = coverage(right);
    let left_usable = left_coverage >= USABLE_NAV_COVERAGE_PERCENT;
    let right_usable = right_coverage >= USABLE_NAV_COVERAGE_PERCENT;
    left_usable
        .cmp(&right_usable)
        .then_with(|| left.entries.len().cmp(&right.entries.len()))
        .then_with(|| left_coverage.cmp(&right_coverage))
        .then_with(|| {
            left.entries
                .iter()
                .filter(|entry| entry.depth > 0)
                .count()
                .cmp(&right.entries.iter().filter(|entry| entry.depth > 0).count())
        })
}

fn coverage(candidate: &ResolvedToc) -> usize {
    candidate.entries.len().saturating_mul(100) / candidate.raw_count.max(1)
}

fn resolve_entry(
    entry: &RawTocEntry,
    assembled: &AssembledDocument,
    index: &mut NavigationIndex,
) -> Option<usize> {
    let section_idx = index.sections_by_path.get(&entry.target.path).copied();
    let section = section_idx.map(|idx| &assembled.rendered_sections[idx]);

    if let (Some(section), Some(fragment)) = (section, entry.target.fragment.as_deref())
        && let Some(&offset) = section.anchors.get(fragment)
        && target_matches_label(assembled, section, offset, &entry.label)
    {
        return Some(offset);
    }

    let entry_key = semantic_key(&entry.label);
    let entry_chars = entry_key.chars().count();

    if let Some(idx) = section_idx
        && let Some(offset) = index.section_headings[idx].unique_match(&entry_key, entry_chars)
    {
        return Some(offset);
    }

    if let Some(offset) = index.global_headings.unique_match(&entry_key, entry_chars) {
        return Some(offset);
    }

    if label_is_landmark(&entry.label)
        && let Some(section) = section
    {
        return entry
            .target
            .fragment
            .as_deref()
            .and_then(|fragment| section.anchors.get(fragment).copied())
            .or(Some(section.range.start));
    }

    index.ensure_detected(assembled);

    if let Some(section) = section {
        let detected = index.detected.as_deref().unwrap_or_default();
        let start = detected.partition_point(|candidate| candidate.offset() < section.range.start);
        let mut unique = None;
        let mut ambiguous = false;
        for candidate in &detected[start..] {
            if candidate.offset() >= section.range.end {
                break;
            }
            if labels_compatible(&entry.label, candidate.label()) {
                if unique.is_some() {
                    ambiguous = true;
                    break;
                }
                unique = Some(candidate.offset());
            }
        }
        if !ambiguous && let Some(offset) = unique {
            return Some(offset);
        }
    }

    index.detected_global.as_ref().and_then(|global| global.unique_match(&entry_key, entry_chars))
}

fn target_matches_label(
    assembled: &AssembledDocument,
    section: &super::RenderedSection,
    offset: usize,
    label: &str,
) -> bool {
    let Some(slice) = assembled.text.get(offset..section.range.end) else {
        return false;
    };
    let sample = slice.chars().take(FRAGMENT_TEXT_LOOKAHEAD_CHARS).collect::<String>();
    if sample
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .is_some_and(|line| labels_compatible(label, line))
    {
        return true;
    }
    if let Some(nearest_distance) =
        section.headings.iter().map(|heading| heading.offset.abs_diff(offset)).min()
        && nearest_distance <= ANCHOR_HEADING_MAX_DISTANCE_BYTES
    {
        return section.headings.iter().any(|heading| {
            heading.offset.abs_diff(offset) == nearest_distance
                && labels_compatible(label, &heading.label)
        });
    }
    false
}

fn parse_target(document_path: &str, href: &str) -> Option<EpubTarget> {
    let (path_with_query, fragment) =
        href.split_once('#').map_or((href, None), |(path, fragment)| {
            (path, (!fragment.is_empty()).then_some(fragment))
        });
    let path = path_with_query.split('?').next().unwrap_or_default();
    let path = if path.is_empty() {
        normalise_archive_name(document_path)
    } else {
        normalise_relative_archive_path(archive_parent(document_path), path)?
    };
    let fragment = fragment.map(|value| percent_decode_str(value).decode_utf8_lossy().into_owned());
    Some(EpubTarget { path, fragment })
}

fn longest_monotonic_subsequence(entries: Vec<TocEntry>) -> Vec<TocEntry> {
    if entries.len() <= 1 {
        return entries;
    }
    let mut tail_offsets = Vec::<usize>::new();
    let mut tail_indices = Vec::<usize>::new();
    let mut predecessors = vec![None; entries.len()];

    for (index, entry) in entries.iter().enumerate() {
        let position = tail_offsets.partition_point(|offset| *offset <= entry.offset);
        if position > 0 {
            predecessors[index] = Some(tail_indices[position - 1]);
        }
        if position == tail_offsets.len() {
            tail_offsets.push(entry.offset);
            tail_indices.push(index);
        } else {
            tail_offsets[position] = entry.offset;
            tail_indices[position] = index;
        }
    }

    let mut selected = Vec::with_capacity(tail_offsets.len());
    let mut cursor = tail_indices.last().copied();
    while let Some(index) = cursor {
        selected.push(index);
        cursor = predecessors[index];
    }
    selected.reverse();
    selected.into_iter().map(|index| entries[index].clone()).collect()
}
