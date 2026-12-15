use aho_corasick::AhoCorasick;

// The rules use substring matching, including overlapping names. Search a
// stream of separate files without retaining a concatenated copy of them.
pub(super) struct References<'a> {
    keys: Vec<&'a str>,
    matcher: Option<AhoCorasick>,
    used: Vec<bool>,
    remaining: usize,
}

impl<'a> References<'a> {
    pub fn new(names: impl Iterator<Item = &'a str>) -> Self {
        let mut keys: Vec<_> = names.collect();
        keys.sort_unstable();
        keys.dedup();
        let remaining = keys.len();
        // Fall back to contains for small sets and if the automaton would
        // exceed its size limit.
        let matcher = if remaining > 4 {
            AhoCorasick::new(&keys).ok()
        } else {
            None
        };
        Self {
            keys,
            matcher,
            used: vec![false; remaining],
            remaining,
        }
    }

    /// Returns true once all names have been found.
    pub fn search(&mut self, text: &str) -> bool {
        if let Some(matcher) = &self.matcher {
            for hit in matcher.find_overlapping_iter(text) {
                let found = &mut self.used[hit.pattern().as_usize()];
                if !*found {
                    *found = true;
                    self.remaining -= 1;
                    if self.remaining == 0 {
                        break;
                    }
                }
            }
        } else {
            for (key, found) in self.keys.iter().zip(&mut self.used) {
                if !*found && text.contains(key) {
                    *found = true;
                    self.remaining -= 1;
                }
            }
        }
        self.remaining == 0
    }

    pub fn contains(&self, name: &str) -> bool {
        self.keys
            .binary_search(&name)
            .is_ok_and(|index| self.used[index])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_overlaps_and_duplicates_without_matching_across_files() {
        let keys = [
            "card",
            "card",
            "postcard",
            "post",
            "postcards",
            "cards",
            "abc",
            "cab",
        ];
        let mut refs = References::new(keys.into_iter());
        assert!(!refs.search("postcards abc"));
        assert!(!refs.search("ab"));
        for key in &keys[..7] {
            assert!(refs.contains(key));
        }
        assert!(!refs.contains("cab"));
        assert!(refs.search("cab"));
    }
}
