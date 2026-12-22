//! The Library's shuffle order: every song once per round, in random order, with a history so
//! ⏮ goes back to what really played. Songs are keyed as in the library; the order follows the
//! folder, so a render that arrives mid-round joins the songs still to come.

use std::collections::HashSet;
use std::hash::{BuildHasher, RandomState};

#[derive(Default)]
pub(super) struct Shuffle {
    /// Played this round, oldest first (without `current`).
    played: Vec<String>,
    current: Option<String>,
    /// Still to come, the next one last.
    upcoming: Vec<String>,
}

/// A random index below `n` (which must not be 0).
fn random(n: usize) -> usize {
    (RandomState::new().hash_one(0u8) % n as u64) as usize
}

impl Shuffle {
    /// A new round, starting from the song that's playing (if any).
    pub(super) fn starting_at(current: Option<String>) -> Shuffle {
        Shuffle { current, ..Default::default() }
    }

    /// Follow the library: forget songs that are gone, and put new ones at random among those to come.
    fn sync(&mut self, songs: &[&str]) {
        let listed: HashSet<&str> = songs.iter().copied().collect();
        self.played.retain(|k| listed.contains(k.as_str()));
        self.upcoming.retain(|k| listed.contains(k.as_str()));
        let have: HashSet<String> = self.played.iter().chain(&self.upcoming).chain(&self.current).cloned().collect();
        for k in songs.iter().filter(|k| !have.contains(**k)) {
            self.upcoming.insert(random(self.upcoming.len() + 1), k.to_string());
        }
    }

    /// The song after the current one; `None` once the round is over.
    pub(super) fn next(&mut self, songs: &[&str]) -> Option<String> {
        self.sync(songs);
        self.upcoming.last().cloned()
    }

    /// As `next`, but starts another round when this one is over.
    pub(super) fn next_or_reshuffle(&mut self, songs: &[&str]) -> Option<String> {
        self.next(songs).or_else(|| {
            self.played.clear();
            self.next(songs)
        })
    }

    /// The song that played before the current one.
    pub(super) fn previous(&mut self, songs: &[&str]) -> Option<String> {
        self.sync(songs);
        self.played.last().cloned()
    }

    /// `key` started playing: a step forward or back, or a song picked from the list (which
    /// plays now instead of later in the round; picked after the round's end, it starts a new one).
    pub(super) fn started(&mut self, key: &str, songs: &[&str]) {
        if self.current.as_deref() == Some(key) {
            return;
        }
        self.sync(songs);
        if self.played.last().is_some_and(|k| k == key) {
            self.played.pop();
            self.upcoming.extend(self.current.replace(key.to_string()));
            return;
        }
        if self.upcoming.is_empty() {
            *self = Shuffle::starting_at(Some(key.to_string()));
            return;
        }
        self.played.retain(|k| k != key);
        self.upcoming.retain(|k| k != key);
        self.played.extend(self.current.replace(key.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SONGS: [&str; 6] = ["a", "b", "c", "d", "e", "f"];

    /// Play on to the end of the round, as Continue does.
    fn play_out(s: &mut Shuffle, songs: &[&str]) -> Vec<String> {
        let mut out = vec![];
        while let Some(k) = s.next(songs) {
            s.started(&k, songs);
            out.push(k);
        }
        out
    }

    fn sorted(mut v: Vec<String>) -> Vec<String> {
        v.sort();
        v
    }

    #[test]
    fn a_round_plays_every_other_song_once_then_ends() {
        let mut s = Shuffle::starting_at(Some("c".into()));
        assert_eq!(sorted(play_out(&mut s, &SONGS)), ["a", "b", "d", "e", "f"]);
        // ⏭ at the end starts another round, not with the song that just played.
        let last = s.current.clone().unwrap();
        let k = s.next_or_reshuffle(&SONGS).unwrap();
        assert_ne!(k, last);
        s.started(&k, &SONGS);
        assert_eq!(play_out(&mut s, &SONGS).len(), 4);
    }

    #[test]
    fn rounds_differ() {
        let orders: HashSet<Vec<String>> = (0..50).map(|_| play_out(&mut Shuffle::default(), &SONGS)).collect();
        assert!(orders.len() > 10, "{} orders in 50 rounds", orders.len());
    }

    #[test]
    fn previous_walks_back_and_next_replays_the_same_way() {
        let mut s = Shuffle::default();
        let order = play_out(&mut s, &SONGS);
        for want in order.iter().rev().skip(1) {
            let k = s.previous(&SONGS).unwrap();
            assert_eq!(&k, want);
            s.started(&k, &SONGS);
        }
        assert_eq!(s.previous(&SONGS), None);
        assert_eq!(play_out(&mut s, &SONGS), order[1..]);
    }

    #[test]
    fn a_picked_song_is_not_repeated() {
        let mut s = Shuffle::starting_at(Some("a".into()));
        s.started("d", &SONGS);
        assert_eq!(s.previous(&SONGS).as_deref(), Some("a"));
        assert_eq!(sorted(play_out(&mut s, &SONGS)), ["b", "c", "e", "f"]);
        // Picked once the round is over: a new round from there.
        let pick = s.played[0].clone();
        s.started(&pick, &SONGS);
        assert_eq!(play_out(&mut s, &SONGS).len(), 5);
    }

    #[test]
    fn follows_the_folder() {
        let mut s = Shuffle::starting_at(Some("a".into()));
        s.next(&["a", "b", "c"]);
        assert_eq!(sorted(play_out(&mut s, &["a", "c", "new"])), ["c", "new"]);
        assert_eq!(Shuffle::default().next_or_reshuffle(&[]), None);
        assert_eq!(Shuffle::starting_at(Some("a".into())).next_or_reshuffle(&["a"]), None);
    }
}
