//! Checked metadata from the retained raster face and original shaping callbacks.
use std::ops::Range;

/// A checked cluster in the exact hard-line layout, independent of paint visibility.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservedTextCluster {
    /// Index of the actual shaped run containing these glyphs.
    pub run_index: usize,
    /// Glyph indices within that run.
    pub glyph_range: Range<usize>,
    /// UTF-8 bytes within the actual hard-line text.
    pub byte_range: Range<usize>,
    /// UTF-16 units within the original DirectWrite hard-line input.
    pub utf16_range: Range<usize>,
}

pub(crate) const MAX_FAMILY_NAMES: u32 = 64;
pub(crate) const MAX_FAMILY_NAME_UNITS: usize = 1024;
const MAX_FAMILY_UNITS: usize = 16384;
const MAX_TEXT_UNITS: usize = 16384;
const MAX_GLYPHS: usize = 8192;
const MAX_RUNS: usize = 1024;

pub(crate) fn checked_family_names(
    count: u32,
    mut read: impl FnMut(u32) -> Option<Vec<u16>>,
) -> Option<Vec<String>> {
    if count == 0 || count > MAX_FAMILY_NAMES {
        return None;
    }
    let mut total = 0usize;
    let mut names = Vec::new();
    for index in 0..count {
        let units = read(index)?;
        let length = units.len().checked_sub(1)?;
        total = total.checked_add(units.len())?;
        if length == 0
            || length > MAX_FAMILY_NAME_UNITS
            || total > MAX_FAMILY_UNITS
            || units.last() != Some(&0)
            || units[..length].contains(&0)
        {
            return None;
        }
        names.push(String::from_utf16(&units[..length]).ok()?);
    }
    names.sort();
    names.dedup();
    Some(names)
}

pub(crate) struct LineTextEvidenceBuilder {
    boundaries: Vec<Option<usize>>,
    next_utf16: usize,
    next_run: usize,
    glyphs: usize,
    clusters: Vec<ObservedTextCluster>,
    valid: bool,
}

impl LineTextEvidenceBuilder {
    pub(crate) fn new(text: &str) -> Self {
        let units = text.encode_utf16().count();
        let valid = units > 0 && units <= MAX_TEXT_UNITS;
        let mut boundaries = Vec::new();
        if valid {
            boundaries.push(Some(0));
            for (byte, ch) in text.char_indices() {
                if ch.len_utf16() == 2 {
                    boundaries.push(None);
                }
                boundaries.push(Some(byte + ch.len_utf8()));
            }
        }
        Self {
            boundaries,
            next_utf16: 0,
            next_run: 0,
            glyphs: 0,
            clusters: Vec::new(),
            valid,
        }
    }

    pub(crate) fn reject_callback(&mut self) {
        self.valid = false;
    }

    pub(crate) fn record_run(
        &mut self,
        run_index: usize,
        text_position: u32,
        text_length: u32,
        bidi_level: u32,
        cluster_map: &[u16],
        glyph_starts: &[usize],
    ) {
        if !self.valid {
            return;
        }
        let Some(clusters) = self.checked_run(
            run_index,
            text_position as usize,
            text_length as usize,
            bidi_level,
            cluster_map,
            glyph_starts,
        ) else {
            self.valid = false;
            return;
        };
        self.next_utf16 += text_length as usize;
        self.next_run += 1;
        self.glyphs += glyph_starts.len();
        self.clusters.extend(clusters);
    }

    fn checked_run(
        &self,
        run_index: usize,
        start: usize,
        length: usize,
        bidi_level: u32,
        cluster_map: &[u16],
        glyph_starts: &[usize],
    ) -> Option<Vec<ObservedTextCluster>> {
        let end = start.checked_add(length)?;
        if run_index != self.next_run
            || run_index >= MAX_RUNS
            || start != self.next_utf16
            || length == 0
            || bidi_level != 0
            || cluster_map.len() != length
            || glyph_starts.is_empty()
            || self.glyphs.checked_add(glyph_starts.len())? > MAX_GLYPHS
            || self.boundaries.get(start).copied().flatten().is_none()
            || self.boundaries.get(end).copied().flatten().is_none()
            || cluster_map.first() != Some(&0)
            || cluster_map.windows(2).any(|pair| pair[0] > pair[1])
            || cluster_map
                .iter()
                .any(|value| *value as usize >= glyph_starts.len())
        {
            return None;
        }
        let mut clusters = Vec::new();
        let mut offset = 0;
        while offset < length {
            let glyph_start = cluster_map[offset] as usize;
            let next = cluster_map[offset..]
                .iter()
                .position(|value| *value as usize != glyph_start)
                .map_or(length, |relative| offset + relative);
            let glyph_end = cluster_map
                .get(next)
                .map_or(glyph_starts.len(), |value| *value as usize);
            let byte_start = self.boundaries.get(start + offset).copied().flatten()?;
            let byte_end = self.boundaries.get(start + next).copied().flatten()?;
            if glyph_start >= glyph_end
                || byte_start >= byte_end
                || glyph_starts
                    .get(glyph_start..glyph_end)?
                    .iter()
                    .any(|raw| *raw != byte_start)
            {
                return None;
            }
            clusters.push(ObservedTextCluster {
                run_index,
                glyph_range: glyph_start..glyph_end,
                byte_range: byte_start..byte_end,
                utf16_range: start + offset..start + next,
            });
            offset = next;
        }
        Some(clusters)
    }

    pub(crate) fn finish(self, emitted_runs: usize) -> Option<Vec<ObservedTextCluster>> {
        if !self.valid
            || self.next_run != emitted_runs
            || self.next_utf16.checked_add(1) != Some(self.boundaries.len())
            || self.clusters.is_empty()
        {
            return None;
        }
        Some(self.clusters)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(values: &[&str]) -> Option<Vec<String>> {
        checked_family_names(values.len() as u32, |index| {
            Some(
                values[index as usize]
                    .encode_utf16()
                    .chain(Some(0))
                    .collect(),
            )
        })
    }

    #[test]
    fn family_names_keep_localizations_and_exact_identity() {
        assert_eq!(
            names(&["Segoe UI", "Segoe", "Segoe UI"]),
            Some(vec!["Segoe".into(), "Segoe UI".into()])
        );
        assert_eq!(
            names(&["Microsoft YaHei", "微软雅黑"]),
            Some(vec!["Microsoft YaHei".into(), "微软雅黑".into()])
        );
    }

    #[test]
    fn family_names_reject_missing_invalid_and_partial_metadata() {
        assert_eq!(names(&[]), None);
        assert_eq!(names(&[""]), None);
        assert_eq!(names(&["a\0b"]), None);
        assert_eq!(checked_family_names(1, |_| Some(vec![0xd800, 0])), None);
        assert_eq!(checked_family_names(1, |_| Some(vec![65])), None);
        assert_eq!(
            checked_family_names(2, |i| (i == 0).then_some(vec![65, 0])),
            None
        );
    }

    #[test]
    fn family_names_enforce_each_allocation_bound() {
        assert_eq!(
            checked_family_names(MAX_FAMILY_NAMES + 1, |_| panic!("must not read")),
            None
        );
        assert_eq!(
            checked_family_names(1, |_| Some(vec![65; MAX_FAMILY_NAME_UNITS + 2])),
            None
        );
        let long = vec![65; MAX_FAMILY_NAME_UNITS];
        assert_eq!(
            checked_family_names(17, |_| Some(long.iter().copied().chain(Some(0)).collect())),
            None
        );
    }

    #[test]
    fn exact_multibyte_clusters_bind_runs_and_glyphs() {
        let mut evidence = LineTextEvidenceBuilder::new("A中😀fi");
        evidence.record_run(0, 0, 2, 0, &[0, 1], &[0, 1]);
        evidence.record_run(1, 2, 4, 0, &[0, 0, 1, 1], &[4, 8]);
        let clusters = evidence.finish(2).unwrap();
        assert_eq!(clusters.len(), 4);
        assert_eq!(
            clusters[2],
            ObservedTextCluster {
                run_index: 1,
                glyph_range: 0..1,
                byte_range: 4..8,
                utf16_range: 2..4
            }
        );
        assert_eq!(clusters[3].byte_range, 8..10);
    }

    #[test]
    fn ligature_combining_and_emoji_sequences_stay_whole_clusters() {
        for text in ["fi", "e\u{301}", "😀\u{fe0f}", "👩\u{200d}💻"] {
            let mut evidence = LineTextEvidenceBuilder::new(text);
            let length = text.encode_utf16().count();
            evidence.record_run(0, 0, length as u32, 0, &vec![0; length], &[0]);
            let clusters = evidence.finish(1).unwrap();
            assert_eq!(clusters.len(), 1);
            assert_eq!(clusters[0].byte_range, 0..text.len());
        }
    }

    #[test]
    fn skipped_callback_and_zero_glyph_span_make_invalidity_sticky() {
        let mut evidence = LineTextEvidenceBuilder::new("abc");
        evidence.record_run(0, 0, 1, 0, &[0], &[0]);
        evidence.reject_callback();
        evidence.record_run(1, 1, 2, 0, &[0, 1], &[1, 2]);
        assert!(evidence.finish(2).is_none());
        let mut evidence = LineTextEvidenceBuilder::new("a");
        evidence.record_run(0, 0, 1, 0, &[0], &[]);
        assert!(evidence.finish(1).is_none());
    }

    #[test]
    fn gaps_overlap_reordering_and_wrong_raw_starts_are_unknown() {
        for (position, bidi, map, starts) in [
            (1, 0, vec![0], vec![1]),
            (0, 1, vec![0], vec![0]),
            (0, 0, vec![1, 0], vec![0, 1]),
            (0, 0, vec![0, 1], vec![0, 0]),
        ] {
            let mut evidence = LineTextEvidenceBuilder::new("ab");
            evidence.record_run(0, position, map.len() as u32, bidi, &map, &starts);
            assert!(evidence.finish(1).is_none());
        }
        let mut evidence = LineTextEvidenceBuilder::new("ab");
        evidence.record_run(0, 0, 1, 0, &[0], &[0]);
        evidence.record_run(1, 0, 1, 0, &[0], &[0]);
        assert!(evidence.finish(2).is_none());
    }

    #[test]
    fn surrogate_interior_empty_and_incomplete_layouts_are_unknown() {
        let mut evidence = LineTextEvidenceBuilder::new("😀");
        evidence.record_run(0, 0, 2, 0, &[0, 1], &[0, 4]);
        assert!(evidence.finish(1).is_none());
        let mut evidence = LineTextEvidenceBuilder::new("ab");
        evidence.record_run(0, 0, 1, 0, &[0], &[0]);
        assert!(evidence.finish(1).is_none());
        assert!(LineTextEvidenceBuilder::new("").finish(0).is_none());
        assert!(
            LineTextEvidenceBuilder::new(&"a".repeat(MAX_TEXT_UNITS + 1))
                .finish(0)
                .is_none()
        );
    }

    #[test]
    fn omitted_or_extra_runs_do_not_claim_complete_coverage() {
        for emitted in [0, 2] {
            let mut evidence = LineTextEvidenceBuilder::new("a");
            evidence.record_run(0, 0, 1, 0, &[0], &[0]);
            assert!(evidence.finish(emitted).is_none());
        }
    }
}
