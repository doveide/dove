//! What the References, Flow and Overview parts share: one question to
//! the engine asked until it answers ([`ask`]), and a list read page by
//! page ([`Listing`]). Rows are built with [`super::rows`].

use std::time::Duration;

use dove_binary::{
    Client,
    wire::{
        Preparing, Status,
        settle::{Settled, settle},
    },
};
use gpui_kit::*;
use serde_json::Value;

use crate::binary::session::{BinaryKey, BinarySession, Place};

/// How many times a question is repeated while Zword prepares the binary
/// (each call itself waits for the preparation up to its budget).
const MAX_WAITS: usize = 240;

/// The active binary, ready to be asked about, and where the user is in it.
#[derive(Clone)]
pub(crate) struct Active {
    pub key: BinaryKey,
    pub client: Client,
    pub binary_id: String,
    pub place: Place,
}

impl Active {
    /// The session's active binary once it is open.
    pub(crate) fn of(session: &Entity<BinarySession>, cx: &App) -> Option<Active> {
        let binary = session.read(cx).active()?;
        if !binary.is_ready() {
            return None;
        }
        Some(Active {
            key: binary.key,
            client: binary.client.clone()?,
            binary_id: binary.binary_id.clone()?,
            place: binary.place.clone().unwrap_or_default(),
        })
    }

    pub(crate) fn binary(&self) -> dove_binary::wire::BinaryRef {
        dove_binary::wire::BinaryRef::Id(self.binary_id.clone())
    }
}

/// Where one question to Zword stands.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum Fetch {
    /// Not asked.
    #[default]
    Idle,
    Loading,
    /// Zword is preparing the binary's indexes: the question is asked again.
    Waiting(Preparing),
    Failed(SharedString),
    /// Answered.
    Done,
}

impl Fetch {
    pub(crate) fn busy(&self) -> bool {
        matches!(self, Fetch::Loading | Fetch::Waiting(_))
    }

    /// The line a part shows while it waits: `Preparing the index, 40%`.
    pub(crate) fn waiting_label(&self) -> Option<SharedString> {
        match self {
            Fetch::Loading => Some("Reading…".into()),
            Fetch::Waiting(preparing) => Some(preparing_label(preparing).into()),
            _ => None,
        }
    }
}

/// `Dove is reading this binary (reference scan, 40%)…`.
pub(crate) fn preparing_label(preparing: &Preparing) -> String {
    let mut detail: Vec<String> = Vec::new();
    if let Some(stage) = &preparing.stage {
        detail.push(stage.replace('_', " "));
    }
    if let Some(progress) = preparing.progress {
        detail.push(format!("{:.0}%", progress * 100.));
    }
    if detail.is_empty() {
        "Dove is reading this binary…".to_owned()
    } else {
        format!("Dove is reading this binary ({})…", detail.join(", "))
    }
}

/// Call `tool` with `arguments` until Zword answers. While it prepares an
/// index or is busy, `waiting` tells the view, and the call is repeated.
/// The answer, or Zword's message.
pub(crate) async fn ask<T: 'static>(
    this: &WeakEntity<T>,
    cx: &mut AsyncApp,
    client: &Client,
    tool: &'static str,
    arguments: Value,
    waiting: impl Fn(&mut T, Preparing, &mut Context<T>),
) -> Result<Value, SharedString> {
    for _ in 0..MAX_WAITS {
        let (client, arguments) = (client.clone(), arguments.clone());
        let reply = cx.background_executor().spawn(async move { client.call(tool, arguments).await }).await;
        match settle(reply) {
            Settled::Answer(reply) => return Ok(reply),
            Settled::Again { after_ms, preparing } => {
                this.update(cx, |this, cx| waiting(this, preparing.unwrap_or_default(), cx))
                    .map_err(|_| SharedString::from("the view was closed"))?;
                cx.background_executor().timer(Duration::from_millis(after_ms)).await;
            }
            Settled::TooLarge(_) => return Err("The answer doesn't fit in one reply.".into()),
            Settled::Failed(message) => return Err(message.into()),
        }
    }
    Err("Dove is still reading this binary. Try again in a moment.".into())
}

/// One page of a list, as any tool's reply gives it.
pub(crate) struct Page<R> {
    pub rows: Vec<R>,
    pub status: Status,
    pub total: Option<usize>,
    pub next: Option<usize>,
    pub note: Option<String>,
    pub reasons: Vec<String>,
}

/// A list read page by page.
#[derive(Clone, Debug)]
pub(crate) struct Listing<R> {
    pub rows: Vec<R>,
    pub status: Status,
    /// Rows over every page, when Zword says.
    pub total: Option<usize>,
    /// Where the next page starts.
    pub next: Option<usize>,
    /// Zword's word on what the rows mean.
    pub note: Option<SharedString>,
    /// Why the answer is partial.
    pub reasons: Vec<SharedString>,
    pub fetch: Fetch,
}

impl<R> Default for Listing<R> {
    fn default() -> Self {
        Self { rows: Vec::new(), status: Status::default(), total: None, next: None, note: None, reasons: Vec::new(), fetch: Fetch::Idle }
    }
}

impl<R> Listing<R> {
    /// Add the page that started at `offset`: the first page replaces the
    /// rows. A page that does not move forward ends the list, so a reply
    /// cannot loop it.
    pub(crate) fn receive(&mut self, offset: usize, page: Page<R>) {
        let Page { rows, status, total, next, note, reasons } = page;
        if offset == 0 {
            self.rows = rows;
            self.reasons.clear();
        } else {
            self.rows.extend(rows);
        }
        if offset == 0 || status != Status::Complete {
            self.status = status;
        }
        self.total = total.or(self.total);
        self.next = next.filter(|&next| next > offset);
        if note.is_some() {
            self.note = note.map(Into::into);
        }
        for reason in reasons {
            let reason = SharedString::from(reason);
            if !self.reasons.contains(&reason) {
                self.reasons.push(reason);
            }
        }
        self.fetch = Fetch::Done;
    }

    /// The count to show: Zword's total, or the rows read.
    pub(crate) fn count(&self) -> usize {
        self.total.unwrap_or(self.rows.len()).max(self.rows.len())
    }

    /// Answered completely, so the list can be kept and shown again.
    pub(crate) fn finished(&self) -> bool {
        self.fetch == Fetch::Done
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn pages_add_up_and_a_page_that_does_not_advance_ends_the_list() {
        let page = |rows: Vec<u32>, status, total, next, reasons: &[&str]| Page {
            rows,
            status,
            total,
            next,
            note: None,
            reasons: reasons.iter().map(|reason| (*reason).to_owned()).collect(),
        };
        let mut listing: Listing<u32> = Listing::default();
        listing.receive(0, page(vec![1, 2], Status::Complete, Some(5), Some(2), &["a"]));
        assert_eq!((listing.rows.len(), listing.next, listing.count()), (2, Some(2), 5));
        listing.receive(2, page(vec![3], Status::Partial, None, Some(2), &["a", "b"]));
        assert_eq!(listing.rows, [1, 2, 3]);
        assert_eq!(listing.next, None, "a next offset that does not move forward ends the list");
        assert_eq!(listing.status, Status::Partial, "a partial later page makes the list partial");
        assert_eq!(listing.reasons, [SharedString::from("a"), SharedString::from("b")]);
        assert!(listing.finished());
        listing.receive(0, page(vec![9], Status::Complete, None, None, &[]));
        assert_eq!((listing.rows.as_slice(), &listing.status), (&[9][..], &Status::Complete), "a first page starts over");
    }

    #[test]
    fn preparing_says_how_far_it_is() {
        assert_eq!(preparing_label(&Preparing::default()), "Dove is reading this binary…");
        let preparing = Preparing { progress: Some(0.4), stage: Some("reference_scan".into()) };
        assert_eq!(preparing_label(&preparing), "Dove is reading this binary (reference scan, 40%)…");
    }
}
