//! WebKit can return an empty cookie jar for a persistent store with no live
//! page. Adapted from ldjx7/multi-agent-account-manager#133 for both readers.

use objc2::{rc::Retained, MainThreadMarker, MainThreadOnly};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use objc2_web_kit::{WKWebView, WKWebViewConfiguration, WKWebsiteDataStore};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::Future;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use uuid::Uuid;

const RETRY_MS: [u64; 4] = [200, 300, 400, 600];
// Background refresh can visit every account. Bound the number of live pages.
const MAX_VIEWS: usize = 4;
static READ_SLOTS: Semaphore = Semaphore::const_new(MAX_VIEWS);

struct CookieView {
  uuid: Uuid,
  started: Instant,
  _view: Retained<WKWebView>,
}

thread_local! {
  static VIEWS: RefCell<VecDeque<CookieView>> = const { RefCell::new(VecDeque::new()) };
}

/// Called from WebKit's main-thread callback, only for an empty raw result.
/// A store that is still empty after warming can legitimately be logged out.
pub(super) fn warming(uuid: Uuid, store: &WKWebsiteDataStore) -> bool {
  if !super::macos_supports_persistent_data_stores() {
    return false;
  }
  let Some(mtm) = MainThreadMarker::new() else {
    return false;
  };
  if let Some(started) =
    VIEWS.with(|views| views.borrow().iter().find(|v| v.uuid == uuid).map(|v| v.started))
  {
    return started.elapsed() < Duration::from_millis(RETRY_MS.iter().sum());
  }

  // Bind the exact store that produced the empty array. The page has no
  // network origin, scripts, user content, or connection to the app's IPC.
  let view = unsafe {
    let config = WKWebViewConfiguration::new(mtm);
    config.setWebsiteDataStore(store);
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1.0, 1.0));
    let view = WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), frame, &config);
    if view
      .loadHTMLString_baseURL(&NSString::from_str("<!doctype html><body></body>"), None)
      .is_none()
    {
      return false;
    }
    view
  };
  let evicted = VIEWS.with(|views| {
    let mut views = views.borrow_mut();
    views.push_back(CookieView {
      uuid,
      started: Instant::now(),
      _view: view,
    });
    if views.len() > MAX_VIEWS {
      views.pop_front()
    } else {
      None
    }
  });
  // Release WebKit objects outside the RefCell borrow.
  drop(evicted);
  true
}

pub(super) fn remove(uuid: Uuid) {
  let removed = VIEWS.with(|views| {
    let mut views = views.borrow_mut();
    let index = views.iter().position(|v| v.uuid == uuid)?;
    views.remove(index)
  });
  drop(removed);
}

/// None means WebKit is warming. Each attempt releases the shared cookie lock
/// before sleeping, so other accounts can still read and write their own data.
pub(super) async fn read_with_warmup<T: Default, F>(mut read: impl FnMut() -> F) -> Result<T, String>
where
  F: Future<Output = Result<Option<T>, String>>,
{
  // Keep a burst of cold-account reads from continuously evicting one
  // another's pages before WebKit finishes loading them.
  let _slot = READ_SLOTS.acquire().await.expect("cookie read slots never close");
  let mut delays = RETRY_MS.into_iter();
  loop {
    if let Some(result) = read().await? {
      return Ok(result);
    }
    let Some(ms) = delays.next() else {
      return Ok(T::default());
    };
    tokio::time::sleep(Duration::from_millis(ms)).await;
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::future::ready;

  #[tokio::test]
  async fn ready_or_filtered_empty_does_not_retry() {
    for value in ["ready", ""] {
      let mut calls = 0;
      let result = read_with_warmup(|| {
        calls += 1;
        ready(Ok(Some(value)))
      })
      .await;
      assert_eq!(result.unwrap(), value);
      assert_eq!(calls, 1);
    }
  }

  #[tokio::test]
  async fn cold_store_stops_retrying_when_ready_or_failed() {
    for result in [Ok(Some("ready")), Err("read failed".to_owned())] {
      let mut steps = [Ok(None), result.clone()].into_iter();
      let actual = read_with_warmup(|| ready(steps.next().unwrap())).await;
      assert_eq!(actual, result.map(Option::unwrap));
    }
  }

  #[tokio::test]
  async fn permanently_empty_store_has_a_bounded_retry_budget() {
    let mut calls = 0;
    let result = read_with_warmup(|| {
      calls += 1;
      ready(Ok(None::<Vec<String>>))
    })
    .await;
    assert!(result.unwrap().is_empty());
    assert_eq!(calls, 1 + RETRY_MS.len());
  }
}
