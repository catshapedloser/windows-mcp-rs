//! Element ids that hold from one read of the screen to the next. Calls sent
//! together are all numbered from the same look, so numbering each read afresh
//! put the later ones on the wrong controls.

use std::collections::HashMap;

pub trait Element: Clone {
    /// Cheap to compute, and equal for any two that are the same element.
    fn key(&self) -> u64;
    fn same(&self, other: &Self) -> bool;
    /// The window it is in.
    fn scope(&self) -> u64;
    /// The read at which it left the screen; None while it may still be there.
    fn gone(&self) -> Option<u64>;
    fn leave(&mut self, read: u64);
    /// This read did not look at its window, so it says nothing about it.
    fn pass_over(&mut self);
}

/// The next table, where an id is an index, and the id each element of `fresh`
/// got in it. What was there before keeps its id, or takes it back on return.
/// Only what was in one of the `looked` windows can be found to have left.
/// Everything else gets a new id, until the table holds `room` of them; after
/// that the longest gone is handed out again, then ones not looked at.
pub fn keep<T: Element>(previous: &[T], fresh: Vec<T>, looked: &[u64], read: u64, room: usize) -> (Vec<T>, Vec<usize>) {
    let mut held: HashMap<u64, Vec<usize>> = HashMap::with_capacity(previous.len());
    for (id, old) in previous.iter().enumerate().rev() {
        held.entry(old.key()).or_default().push(id);
    }
    let found: Vec<Option<usize>> = fresh
        .iter()
        .map(|new| {
            let at = held.get_mut(&new.key())?;
            let i = at.iter().rposition(|&id| previous[id].same(new))?;
            Some(at.remove(i))
        })
        .collect();
    let mut table = previous.to_vec();
    let mut here = vec![false; table.len()];
    for &id in found.iter().flatten() {
        here[id] = true;
    }
    for (old, _) in table.iter_mut().zip(&here).filter(|(old, here)| !**here && old.gone().is_none()) {
        if looked.contains(&old.scope()) {
            old.leave(read);
        } else {
            old.pass_over();
        }
    }
    let mut spare: Vec<usize> = (0..table.len()).filter(|&id| !here[id]).collect();
    spare.sort_by_key(|&id| table[id].gone().unwrap_or(u64::MAX));
    let mut spare = spare.into_iter();
    let ids = fresh
        .into_iter()
        .zip(found)
        .map(|(new, id)| {
            let id = id
                .or_else(|| (table.len() >= room).then(|| spare.next()).flatten())
                .unwrap_or(table.len());
            if id == table.len() {
                table.push(new);
            } else {
                table[id] = new;
            }
            id
        })
        .collect();
    (table, ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug)]
    struct Item(&'static str, u64, Option<u64>);

    impl Element for Item {
        fn key(&self) -> u64 {
            self.0.len() as u64
        }
        fn same(&self, other: &Item) -> bool {
            self.0 == other.0
        }
        fn scope(&self) -> u64 {
            self.1
        }
        fn gone(&self) -> Option<u64> {
            self.2
        }
        fn leave(&mut self, read: u64) {
            self.2 = Some(read);
        }
        fn pass_over(&mut self) {}
    }

    /// A read of window 1.
    fn read(previous: &[Item], names: &[&'static str], at: u64, room: usize) -> (Vec<Item>, Vec<usize>) {
        keep(previous, names.iter().map(|n| Item(n, 1, None)).collect(), &[1], at, room)
    }

    #[test]
    fn something_new_at_the_top_moves_no_other_id() {
        let (first, ids) = read(&[], &["name", "email", "qty"], 1, 100);
        assert_eq!(ids, [0, 1, 2]);
        let (_, ids) = read(&first, &["autofill", "name", "email", "qty"], 2, 100);
        assert_eq!(ids, [3, 0, 1, 2]);
    }

    #[test]
    fn a_vanished_id_points_at_nothing_and_comes_back_with_its_element() {
        let (first, _) = read(&[], &["save", "close"], 1, 100);
        let (second, ids) = read(&first, &["close", "open"], 2, 100);
        assert_eq!(ids, [1, 2]);
        assert_eq!(second[0].gone(), Some(2));
        let (third, ids) = read(&second, &["save", "open"], 3, 100);
        assert_eq!(ids, [0, 2]);
        assert_eq!((third[0].gone(), third[1].gone()), (None, Some(3)));
    }

    #[test]
    fn a_look_at_a_popup_loses_nothing_behind_it() {
        let (form, _) = read(&[], &["name", "qty"], 1, 100);
        let popup = vec![Item("suggestion", 2, None)];
        let (table, ids) = keep(&form, popup, &[2], 2, 100);
        assert_eq!(ids, [2]);
        assert!(table.iter().all(|i| i.gone().is_none()));
        assert_eq!(read(&table, &["name", "qty"], 3, 100).1, [0, 1]);
    }

    #[test]
    fn two_alike_keep_their_order() {
        let (first, ids) = read(&[], &["more", "more"], 1, 100);
        assert_eq!(ids, [0, 1]);
        assert_eq!(read(&first, &["more", "more", "more"], 2, 100).1, [0, 1, 2]);
    }

    #[test]
    fn a_full_table_hands_out_the_longest_gone_first() {
        let (first, _) = read(&[], &["a", "b", "c"], 1, 3);
        let (second, _) = read(&first, &["b", "c"], 2, 3);
        let (third, _) = read(&second, &["c"], 3, 3);
        let (table, ids) = read(&third, &["c", "d", "e", "f"], 4, 3);
        assert_eq!(ids, [2, 0, 1, 3], "a left first, then b, then it grows");
        assert_eq!(table.len(), 4);
    }
}
