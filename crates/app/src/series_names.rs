//! File series shared by folder playlists and automatic subtitle matching.

use std::collections::BTreeMap;
use unicode_segmentation::{Graphemes, UnicodeSegmentation};

const CHINESE_NUMBER_CHARACTERS: &str = "零一二三四五六七八九十";

pub(crate) struct SeriesGroup {
    pub(crate) prefix: String,
    pub(crate) members: Vec<usize>,
}

pub(crate) fn group_series_names(stems: &[String]) -> Vec<SeriesGroup> {
    let mut graphemes = stems
        .iter()
        .map(|stem| stem.graphemes(true))
        .collect::<Vec<_>>();
    let members = (0..stems.len()).collect();
    let mut groups = Vec::new();
    split_series_group(members, &mut graphemes, String::new(), &mut groups);
    groups
}

fn split_series_group(
    members: Vec<usize>,
    graphemes: &mut [Graphemes<'_>],
    mut prefix: String,
    result: &mut Vec<SeriesGroup>,
) {
    // Branches partition the names. Each iterator only needs to move forward
    // as far as the shared prefix or the first episode number.
    while members.len() >= 3 {
        let mut branches = BTreeMap::<Option<&str>, Vec<usize>>::new();
        for &member in &members {
            let branch = graphemes[member].next();
            branches.entry(branch).or_default().push(member);
        }
        if branches.len() == 1 {
            if let Some(Some(next)) = branches.keys().next() {
                prefix.push_str(next);
                continue;
            }
            break;
        }
        let largest_branch = branches.values().map(Vec::len).max().unwrap_or_default();
        let mut chinese_number_count = 0;
        let stop_for_number = branches.keys().any(|branch| {
            branch.is_some_and(|value| {
                if value.chars().any(|character| character.is_ascii_digit()) {
                    return true;
                }
                if value
                    .chars()
                    .any(|character| CHINESE_NUMBER_CHARACTERS.contains(character))
                {
                    chinese_number_count += 1;
                }
                chinese_number_count >= 3
            })
        });
        if stop_for_number || largest_branch < 3 {
            break;
        }

        for (branch, children) in branches {
            let mut child_prefix = prefix.clone();
            if let Some(branch) = branch {
                child_prefix.push_str(branch);
            }
            split_series_group(children, graphemes, child_prefix, result);
        }
        return;
    }

    result.push(SeriesGroup { prefix, members });
}

#[cfg(test)]
mod tests {
    use super::group_series_names;

    #[test]
    fn shorter_stems_and_combined_characters_keep_their_own_branches() {
        let stems = [
            "Cafe\u{301} 🎬",
            "Cafe\u{301} 🎬 A.03",
            "Cafe\u{302} 🎬",
            "Cafe\u{301} 🎬 A.01",
            "Cafe\u{301} 🎬 A.02",
        ]
        .map(str::to_owned);
        let groups = group_series_names(&stems);
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].prefix, "Cafe\u{301} 🎬");
        assert_eq!(groups[0].members, [0]);
        assert_eq!(groups[1].prefix, "Cafe\u{301} 🎬 A.0");
        assert_eq!(groups[1].members, [1, 3, 4]);
        assert_eq!(groups[2].prefix, "Cafe\u{302}");
        assert_eq!(groups[2].members, [2]);
    }
}
