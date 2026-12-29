//! Match ordered subtitle candidates to media stems.
use super::super::{
    filename_distance::edit_distance_bounded, subtitle_priority::priority_occurrences,
    subtitle_series::SeriesMatches,
};
use riina_core::subtitle_controls::{AutoLoadMode, AutoLoadPreferences};
use std::{cell::OnceCell, collections::HashMap, path::PathBuf};
use unicode_segmentation::UnicodeSegmentation;

const MAX_MATCHED_SUBTITLES: usize = 64;
const MAX_FUZZY_STEM_CHARACTERS: usize = 256;
const MAX_FUZZY_PAIRS: usize = 10_000;

pub(super) struct FolderMatcher<'a> {
    stems: &'a [String],
    candidates: &'a [(PathBuf, String)],
    mode: AutoLoadMode,
    priority: Vec<String>,
    direct: OnceCell<StemMatches<'a>>,
    series: OnceCell<SeriesMatches<'a>>,
    episodes: OnceCell<EpisodeMatches<'a>>,
    fuzzy: OnceCell<HashMap<&'a str, Vec<PathBuf>>>,
}

impl<'a> FolderMatcher<'a> {
    pub(super) fn new(
        stems: &'a [String],
        candidates: &'a [(PathBuf, String)],
        preferences: &AutoLoadPreferences,
    ) -> Self {
        Self {
            stems,
            candidates,
            mode: preferences.mode,
            priority: preferences
                .priority_keywords
                .split(',')
                .map(str::trim)
                .filter(|keyword| !keyword.is_empty())
                .map(str::to_owned)
                .collect(),
            direct: OnceCell::new(),
            series: OnceCell::new(),
            episodes: OnceCell::new(),
            fuzzy: OnceCell::new(),
        }
    }

    pub(super) fn matching_files(&self, media_stem: &str) -> Vec<PathBuf> {
        if self.candidates.is_empty() {
            return Vec::new();
        }
        let mut found = match self.mode {
            AutoLoadMode::Disabled => return Vec::new(),
            AutoLoadMode::Filename => self.filename_matches(media_stem),
            AutoLoadMode::Intelligent => self.intelligent_matches(media_stem),
        };
        prioritize(&mut found, &self.priority);
        found
    }

    fn filename_matches(&self, media_stem: &str) -> Vec<PathBuf> {
        // For long names, prepare the pattern once for the whole folder. The
        // short-string search and equal-length comparisons are already cheap.
        let finder = OnceCell::new();
        self.candidates
            .iter()
            .filter(|(_, stem)| {
                if media_stem.len() <= 32 || stem.len() <= media_stem.len() {
                    return stem.contains(media_stem);
                }
                finder
                    .get_or_init(|| memchr::memmem::Finder::new(media_stem))
                    .find(stem.as_bytes())
                    .is_some()
            })
            .map(|(path, _)| path.clone())
            .collect()
    }

    fn intelligent_matches(&self, media_stem: &str) -> Vec<PathBuf> {
        let direct = self
            .direct
            .get_or_init(|| StemMatches::new(self.candidates));
        let mut found: Vec<_> = direct
            .for_media(media_stem)
            .map(|index| self.candidates[index].0.clone())
            .collect();
        let episodes = self
            .episodes
            .get_or_init(|| EpisodeMatches::new(self.stems, self.candidates));
        found.extend(episodes.for_media(media_stem));
        let series = self
            .series
            .get_or_init(|| SeriesMatches::new(self.stems, self.candidates));
        found.extend(series.for_media(media_stem));
        found.sort();
        found.dedup();
        if found.is_empty() {
            let fuzzy = self
                .fuzzy
                .get_or_init(|| fuzzy_matches(self.stems, self.candidates, direct));
            return fuzzy.get(media_stem).cloned().unwrap_or_default();
        }
        found
    }
}

fn prioritize(found: &mut Vec<PathBuf>, priority_keywords: &[String]) {
    found.sort_by(|left, right| {
        priority_occurrences(right, priority_keywords)
            .cmp(&priority_occurrences(left, priority_keywords))
            .then_with(|| {
                left.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_lowercase()
                    .cmp(
                        &right
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .to_lowercase(),
                    )
            })
            .then_with(|| left.cmp(right))
    });
    found.truncate(MAX_MATCHED_SUBTITLES);
}

// Keep the original subtitle indices for the fuzzy matcher and priority ties.
struct StemMatches<'a>(Vec<(&'a str, usize)>);

impl<'a> StemMatches<'a> {
    fn new(subtitles: &'a [(PathBuf, String)]) -> Self {
        let mut stems: Vec<_> = subtitles
            .iter()
            .enumerate()
            .map(|(index, (_, stem))| (stem.as_str(), index))
            .collect();
        stems.sort_unstable();
        Self(stems)
    }

    fn for_media(&self, media: &str) -> impl Iterator<Item = usize> {
        let start = self.0.partition_point(|(stem, _)| *stem < media);
        self.0[start..]
            .iter()
            .map_while(move |(stem, index)| Some((stem.strip_prefix(media)?, *index)))
            .filter(|(suffix, _)| {
                suffix
                    .chars()
                    .next()
                    .is_none_or(|character| matches!(character, '.' | '_' | '-' | ' ' | '[' | '('))
            })
            .map(|(_, index)| index)
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum SeriesToken {
    Number(u64),
    Text(String),
}

impl From<String> for SeriesToken {
    fn from(token: String) -> Self {
        token
            .parse::<u64>()
            .map_or_else(|_| Self::Text(token), Self::Number)
    }
}

#[derive(Hash, PartialEq, Eq)]
enum SeriesPatternToken {
    Number,
    Text(String),
}

struct EpisodeMatches<'a> {
    identities: HashMap<&'a str, Vec<SeriesToken>>,
    subtitles: Vec<(&'a PathBuf, Vec<SeriesToken>)>,
}

impl<'a> EpisodeMatches<'a> {
    fn new(stems: &'a [String], subtitles: &'a [(PathBuf, String)]) -> Self {
        let tokens: Vec<_> = stems
            .iter()
            .map(|stem| filename_token_ranges(stem))
            .collect();
        let mut identities = HashMap::new();
        for (pattern, members) in series_patterns(&tokens) {
            let Some(last) = varying_numbers(&pattern, &members, &tokens).next_back() else {
                continue;
            };
            for member in members {
                let identity = tokens[member][..=last]
                    .iter()
                    .map(|(token, _)| token.clone().into())
                    .collect();
                identities.insert(stems[member].as_str(), identity);
            }
        }
        let mut subtitles: Vec<_> = if identities.is_empty() {
            Vec::new()
        } else {
            subtitles
                .iter()
                .map(|(path, stem)| {
                    let tokens: Vec<_> = filename_tokens(stem)
                        .into_iter()
                        .map(SeriesToken::from)
                        .collect();
                    (path, tokens)
                })
                .collect()
        };
        // Token prefixes are contiguous in lexical order. Look up each episode
        // without comparing it to every subtitle in the folder.
        subtitles.sort_unstable_by(|left, right| left.1.cmp(&right.1));
        Self {
            identities,
            subtitles,
        }
    }

    fn for_media(&self, media_stem: &str) -> impl Iterator<Item = PathBuf> {
        self.identities
            .get(media_stem)
            .into_iter()
            .flat_map(|identity| {
                let start = self
                    .subtitles
                    .partition_point(|(_, tokens)| tokens < identity);
                self.subtitles[start..]
                    .iter()
                    .take_while(move |(_, tokens)| tokens.starts_with(identity))
                    .map(|(path, _)| (*path).clone())
            })
    }
}

fn filename_tokens(filename: &str) -> Vec<String> {
    filename_token_ranges(filename)
        .into_iter()
        .map(|(token, _)| token)
        .collect()
}

fn filename_token_ranges(filename: &str) -> Vec<(String, usize)> {
    let mut tokens = Vec::new();
    let mut token = String::new();
    let mut token_start = 0;
    let mut previous_kind = None;
    for (offset, character) in filename.char_indices() {
        let kind = if character.is_ascii_digit() {
            Some(true)
        } else if character.is_alphanumeric() {
            Some(false)
        } else {
            None
        };
        if (kind.is_none() || previous_kind.is_some_and(|previous| Some(previous) != kind))
            && !token.is_empty()
        {
            tokens.push((std::mem::take(&mut token), token_start));
        }
        if kind.is_some() {
            if token.is_empty() {
                token_start = offset;
            }
            token.extend(character.to_lowercase());
        }
        previous_kind = kind;
    }
    if !token.is_empty() {
        tokens.push((token, token_start));
    }
    tokens
}

fn series_patterns(
    tokens: &[Vec<(String, usize)>],
) -> impl Iterator<Item = (Vec<SeriesPatternToken>, Vec<usize>)> {
    let mut groups = HashMap::<Vec<SeriesPatternToken>, Vec<usize>>::new();
    for (index, filename_tokens) in tokens.iter().enumerate() {
        let pattern = filename_tokens
            .iter()
            .map(|(token, _)| {
                token.parse::<u64>().map_or_else(
                    |_| SeriesPatternToken::Text(token.clone()),
                    |_| SeriesPatternToken::Number,
                )
            })
            .collect();
        groups.entry(pattern).or_default().push(index);
    }
    groups.into_iter().filter(|(_, members)| members.len() >= 3)
}

fn varying_numbers<'a>(
    pattern: &'a [SeriesPatternToken],
    members: &'a [usize],
    tokens: &'a [Vec<(String, usize)>],
) -> impl DoubleEndedIterator<Item = usize> + 'a {
    (0..pattern.len()).filter(|token_index| {
        matches!(pattern[*token_index], SeriesPatternToken::Number)
            && members.iter().any(|member| {
                tokens[*member][*token_index].0.parse::<u64>()
                    != tokens[members[0]][*token_index].0.parse::<u64>()
            })
    })
}

fn series_split_offsets(stems: &[String]) -> Vec<usize> {
    let tokens = stems
        .iter()
        .map(|stem| filename_token_ranges(stem))
        .collect::<Vec<_>>();
    let mut offsets = vec![0; stems.len()];
    for (pattern, members) in series_patterns(&tokens) {
        let Some(first_varying) = varying_numbers(&pattern, &members, &tokens).next() else {
            continue;
        };
        for member in members {
            offsets[member] = tokens[member][first_varying].1;
        }
    }
    offsets
}

fn fuzzy_matches<'a>(
    sibling_stems: &'a [String],
    subtitles: &[(PathBuf, String)],
    direct: &StemMatches<'_>,
) -> HashMap<&'a str, Vec<PathBuf>> {
    let mut unmatched_media = Vec::new();
    let mut matched = vec![false; subtitles.len()];
    for (index, media) in sibling_stems.iter().enumerate() {
        let mut matches = direct.for_media(media).peekable();
        if matches.peek().is_none() {
            unmatched_media.push(index);
        }
        for candidate in matches {
            matched[candidate] = true;
        }
    }
    let unmatched_subtitles = matched
        .iter()
        .enumerate()
        .filter_map(|(index, matched)| (!matched).then_some(index))
        .collect::<Vec<_>>();
    if unmatched_media.is_empty()
        || unmatched_subtitles.is_empty()
        || unmatched_media
            .len()
            .saturating_mul(unmatched_subtitles.len())
            >= MAX_FUZZY_PAIRS
    {
        return HashMap::new();
    }
    let media_split_offsets = series_split_offsets(sibling_stems);
    let subtitle_stems = subtitles
        .iter()
        .map(|(_, stem)| stem.clone())
        .collect::<Vec<_>>();
    let subtitle_split_offsets = series_split_offsets(&subtitle_stems);
    let mut distances = vec![vec![None; unmatched_subtitles.len()]; unmatched_media.len()];
    for (media_index, video_index) in unmatched_media.iter().enumerate() {
        let video = &sibling_stems[*video_index];
        if video.graphemes(true).count() > MAX_FUZZY_STEM_CHARACTERS {
            continue;
        }
        for (subtitle_index, subtitle_index_in_all) in unmatched_subtitles.iter().enumerate() {
            let subtitle = &subtitles[*subtitle_index_in_all].1;
            if subtitle.graphemes(true).count() > MAX_FUZZY_STEM_CHARACTERS
                || episode_number_conflicts(video, subtitle)
            {
                continue;
            }
            let threshold =
                (video.graphemes(true).count() + subtitle.graphemes(true).count()) * 3 / 5;
            let limit = threshold.saturating_sub(1);
            let video_split = media_split_offsets[*video_index];
            let subtitle_split = subtitle_split_offsets[*subtitle_index_in_all];
            let (video_prefix, video_suffix) = video.split_at(video_split);
            let (subtitle_prefix, subtitle_suffix) = subtitle.split_at(subtitle_split);
            let Some(prefix_distance) = edit_distance_bounded(video_prefix, subtitle_prefix, limit)
            else {
                continue;
            };
            let Some(suffix_distance) =
                edit_distance_bounded(video_suffix, subtitle_suffix, limit - prefix_distance)
            else {
                continue;
            };
            let distance = prefix_distance + suffix_distance;
            distances[media_index][subtitle_index] = Some(distance);
        }
    }

    let nearest_video_distance = (0..unmatched_subtitles.len())
        .map(|subtitle_index| {
            distances
                .iter()
                .filter_map(|video| video[subtitle_index])
                .min()
        })
        .collect::<Vec<_>>();
    distances
        .into_iter()
        .zip(unmatched_media)
        .filter_map(|(row, media_index)| {
            let nearest = row.iter().flatten().min().copied()?;
            let found = row
                .into_iter()
                .enumerate()
                .filter(|(index, distance)| {
                    *distance == Some(nearest) && *distance == nearest_video_distance[*index]
                })
                .map(|(index, _)| subtitles[unmatched_subtitles[index]].0.clone())
                .collect();
            Some((sibling_stems[media_index].as_str(), found))
        })
        .collect()
}

fn episode_number_conflicts(media_stem: &str, subtitle_stem: &str) -> bool {
    let media = filename_tokens(media_stem);
    let subtitle = filename_tokens(subtitle_stem);
    media
        .iter()
        .zip(&subtitle)
        .enumerate()
        .any(|(index, (left, right))| {
            left.parse::<u64>()
                .ok()
                .zip(right.parse::<u64>().ok())
                .is_some_and(|(left_number, right_number)| {
                    left_number != right_number && media[..index] == subtitle[..index] && index > 0
                })
        })
}
