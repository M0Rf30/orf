// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use orf_api::SearchResponse;
use soulseek_rs::Client;
use tokio::sync::mpsc;

use crate::bridge::{SearchRoute, Shared};
use crate::error::{Error, Result};
use crate::event::EngineEvent;

/// The responses to one search, in the order they arrive.
///
/// Ends when the search window has passed. Dropping it stops the search early.
pub struct SearchStream {
    id: u32,
    responses: mpsc::UnboundedReceiver<Result<SearchResponse>>,
    cancel: Arc<AtomicBool>,
}

impl SearchStream {
    /// Identifies the search in [`EngineEvent`]s.
    #[must_use]
    pub fn id(&self) -> u32 {
        self.id
    }

    /// The next peer's answer; `None` once the window has closed. An `Err` (the session was
    /// lost) is the last item.
    pub async fn next(&mut self) -> Option<Result<SearchResponse>> {
        self.responses.recv().await
    }
}

impl Drop for SearchStream {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub(crate) fn start(
    client: Arc<Client>,
    shared: Arc<Shared>,
    id: u32,
    query: &str,
    timeout: Duration,
    wishlist: bool,
) -> Result<SearchStream> {
    // A search that finds the session already gone fails here rather than as a silent stream.
    if let Some(loss) = client.session_loss() {
        return Err(Error::SessionLost(loss.to_string()));
    }
    let (tx, responses) = mpsc::unbounded_channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let query = query.to_owned();
    // The route exists before the query is on the wire, so no response can miss it. Responses
    // reach it as events (see the `bridge` module); this thread only waits out the window.
    shared.routes.add_search(SearchRoute::new(
        id,
        query.clone(),
        tx.clone(),
        cancel.clone(),
    ));
    let window = {
        let shared = shared.clone();
        let cancel = cancel.clone();
        move || {
            let request = Request {
                id,
                query: &query,
                timeout,
                wishlist,
            };
            run(&client, &shared, &request, tx, cancel);
        }
    };
    if let Err(source) = std::thread::Builder::new()
        .name(format!("orf-search-{id}"))
        .spawn(window)
    {
        shared
            .routes
            .finish_search(&shared.events, id, &[], |_| false);
        return Err(Error::Io {
            context: "cannot start the search thread".into(),
            source,
        });
    }
    Ok(SearchStream {
        id,
        responses,
        cancel,
    })
}

/// What one search sends and how long it waits.
struct Request<'a> {
    id: u32,
    query: &'a str,
    timeout: Duration,
    /// Sent as a wishlist search (server code 103).
    wishlist: bool,
}

fn run(
    client: &Client,
    shared: &Shared,
    request: &Request<'_>,
    tx: mpsc::UnboundedSender<Result<SearchResponse>>,
    cancel: Arc<AtomicBool>,
) {
    let &Request {
        id,
        query,
        timeout,
        wishlist,
    } = request;
    // Results of an earlier search for the same words are not this one's.
    if !shared.routes.query_shared(id, query) {
        let _ = client.forget_search(query);
    }
    shared.emit(EngineEvent::SearchStarted {
        id,
        query: query.to_owned(),
    });
    // Sends the query, then waits out the window (or the cancel flag). A wishlist search goes
    // out as one (server code 103), which the server rate-limits to its wishlist interval.
    let outcome = if wishlist {
        client.start_wishlist_search(query).map(|()| {
            Client::collect_for(timeout, Some(cancel));
            client.get_search_results(query)
        })
    } else {
        client.search_with_cancel(query, timeout, Some(cancel))
    };
    let (results, failure) = match outcome {
        Ok(results) => (
            results,
            client
                .session_loss()
                .map(|loss| Error::SessionLost(loss.to_string())),
        ),
        Err(error) => (Vec::new(), Some(error.into())),
    };
    // Answers the events had not delivered when the window closed.
    let responses = shared
        .routes
        .finish_search(&shared.events, id, &results, |user| shared.is_ignored(user));
    if let Some(error) = failure {
        let _ = tx.send(Err(error));
    }
    // The library keeps its results by query text: another live search for it still needs them.
    if !shared.routes.query_shared(id, query) {
        let _ = client.forget_search(query);
    }
    shared.emit(EngineEvent::SearchFinished { id, responses });
}
