//! A list read from Zword a page at a time: the rows so far, where the
//! next page starts (an offset or a cursor), how complete the answer is,
//! and the page on its way.

use dove_binary::{
    Client,
    wire::{Preparing, Status},
};
use gpui_kit::*;
use serde_json::Value;

use super::fetch;

/// Why a list stops when Zword's continuation does not move on.
pub(super) const STUCK: &str = "The next page did not move past this one; the rest of the list is left out.";

/// Where a page starts: an offset, or a search's cursor (`None` for the
/// first page).
pub(super) trait Continuation {
    /// `self`, a reply's continuation, lies past `from`, where that page
    /// started: following it cannot ask for the same page again.
    fn advances(&self, from: &Self) -> bool;
}

impl Continuation for usize {
    fn advances(&self, from: &usize) -> bool {
        self > from
    }
}

impl Continuation for Option<String> {
    fn advances(&self, from: &Option<String>) -> bool {
        self.is_some() && self != from
    }
}

/// One page as a tab reads it.
pub(super) struct Page<T, C> {
    pub rows: Vec<T>,
    pub total: Option<usize>,
    /// Where the next page starts; `None` at the end.
    pub next: Option<C>,
    pub status: Status,
    /// What Zword says about the answer (partial reasons, its note).
    pub notes: Vec<String>,
}

pub(super) struct Paged<T, C> {
    pub rows: Vec<T>,
    pub total: Option<usize>,
    pub next: Option<C>,
    pub status: Status,
    pub notes: Vec<String>,
    /// Zword is preparing an index for the page asked for.
    pub preparing: Option<Preparing>,
    pub error: Option<String>,
    pub loading: Option<Task<()>>,
    /// At least one page arrived.
    pub loaded: bool,
}

impl<T, C: Continuation> Paged<T, C> {
    /// An empty list whose first page starts at `start`.
    pub fn new(start: C) -> Paged<T, C> {
        Paged {
            rows: Vec::new(),
            total: None,
            next: Some(start),
            status: Status::Missing,
            notes: Vec::new(),
            preparing: None,
            error: None,
            loading: None,
            loaded: false,
        }
    }

    /// Where the next page starts, when one is wanted and none is on its way.
    pub fn wants(&self) -> Option<&C> {
        self.next.as_ref().filter(|_| self.loading.is_none() && self.error.is_none())
    }

    /// Take the page that started at `from`. A continuation that does not
    /// move past `from` ends the list (with a note) rather than asking for
    /// the same page again and again.
    pub fn receive(&mut self, page: Result<Page<T, C>, String>, from: &C) {
        self.loading = None;
        self.preparing = None;
        match page {
            Ok(page) => {
                self.rows.extend(page.rows);
                self.total = page.total.or(self.total);
                self.status = page.status;
                if !page.notes.is_empty() || page.next.is_none() {
                    self.notes = page.notes;
                }
                self.next = page.next;
                if self.next.as_ref().is_some_and(|next| !next.advances(from)) {
                    self.next = None;
                    self.status = Status::Partial;
                    self.notes.push(STUCK.to_owned());
                }
                self.loaded = true;
            }
            Err(message) => self.error = Some(message),
        }
    }
}

/// Fetch the page that starts at `from` on a task: `parse` reads Zword's
/// reply, `slot` finds the list it belongs to (gone when the binary closed
/// or the query changed; the task is then dropped with it).
pub(super) fn load<V: 'static, T: 'static, C: Continuation + 'static>(
    cx: &mut Context<V>,
    client: Client,
    tool: &'static str,
    arguments: Value,
    from: C,
    parse: impl FnOnce(&Value) -> Result<Page<T, C>, String> + 'static,
    slot: impl Fn(&mut V) -> Option<&mut Paged<T, C>> + 'static,
) -> Task<()> {
    cx.spawn(async move |this, cx| {
        let executor = cx.background_executor().clone();
        let reply = fetch::call(&client, tool, arguments, &executor, |preparing| {
            let _ = this.update(cx, |view, cx| {
                if let Some(paged) = slot(view) {
                    paged.preparing = Some(preparing.unwrap_or_default());
                    cx.notify();
                }
            });
        })
        .await;
        let page = reply.and_then(|reply| parse(&reply));
        let _ = this.update(cx, |view, cx| {
            if let Some(paged) = slot(view) {
                paged.receive(page, &from);
            }
            cx.notify();
        });
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    fn page<C>(rows: Vec<u32>, next: Option<C>) -> Result<Page<u32, C>, String> {
        Ok(Page { rows, total: None, next, status: Status::Complete, notes: Vec::new() })
    }

    #[test]
    fn an_offset_that_does_not_advance_ends_the_list() {
        let mut paged: Paged<u32, usize> = Paged::new(0);
        paged.receive(page(vec![1, 2], Some(2)), &0);
        assert_eq!(paged.wants(), Some(&2));
        // An empty page that points at itself (or back) would be asked for
        // on every frame.
        paged.receive(page(Vec::new(), Some(2)), &2);
        assert_eq!(paged.wants(), None);
        assert_eq!(paged.status, Status::Partial);
        assert_eq!(paged.notes, [STUCK]);
        assert_eq!(paged.rows, [1, 2]);
        let mut back: Paged<u32, usize> = Paged::new(0);
        back.receive(page(vec![1], Some(0)), &0);
        assert_eq!(back.wants(), None);
    }

    #[test]
    fn a_cursor_that_repeats_ends_the_list() {
        let mut paged: Paged<u32, Option<String>> = Paged::new(None);
        paged.receive(page(vec![1], Some(Some("c1".to_owned()))), &None);
        assert_eq!(paged.wants(), Some(&Some("c1".to_owned())));
        paged.receive(page(vec![2], Some(Some("c1".to_owned()))), &Some("c1".to_owned()));
        assert_eq!(paged.wants(), None);
        assert_eq!(paged.notes, [STUCK]);
        // The end of the list is no continuation at all.
        let mut done: Paged<u32, Option<String>> = Paged::new(None);
        done.receive(page(vec![1], None), &None);
        assert!(done.wants().is_none() && done.notes.is_empty() && done.status == Status::Complete);
    }
}
