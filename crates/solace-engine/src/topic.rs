//! Topic subscriptions: Solace wildcard matching and a router that fans
//! direct messages out to the subscriptions that match them.
//!
//! Wildcards (Solace SMF syntax), levels separated by `/`:
//! * `*` alone matches exactly one level; `abc*` matches a level starting with `abc`;
//! * `>` as the last level matches one or more remaining levels.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use crate::backend::MessageSink;
use crate::model::{DestKind, InboundMessage};

/// `true` if `topic` matches the subscription `pattern`.
pub fn matches(pattern: &str, topic: &str) -> bool {
    let p: Vec<&str> = pattern.split('/').collect();
    let t: Vec<&str> = topic.split('/').collect();
    for (i, level) in p.iter().enumerate() {
        if *level == ">" && i == p.len() - 1 {
            return t.len() > i;
        }
        let Some(actual) = t.get(i) else { return false };
        match level.strip_suffix('*') {
            Some(prefix) => {
                if !actual.starts_with(prefix) {
                    return false;
                }
            }
            None => {
                if level != actual {
                    return false;
                }
            }
        }
    }
    t.len() == p.len()
}

struct Route {
    id: u64,
    pattern: String,
    sink: MessageSink,
}

/// Fan-out of direct messages to local subscriptions. Broker subscriptions
/// are reference counted per pattern by the caller via the `first` / `last`
/// flags returned from [`TopicRouter::add`] / [`TopicRouter::remove`].
#[derive(Default)]
pub struct TopicRouter {
    routes: Mutex<Vec<Route>>,
    next: AtomicU64,
}

impl TopicRouter {
    /// Returns (route id, first route for this pattern).
    pub fn add(&self, pattern: &str, sink: MessageSink) -> (u64, bool) {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let mut routes = self.routes.lock().unwrap_or_else(|e| e.into_inner());
        let first = !routes.iter().any(|r| r.pattern == pattern);
        routes.push(Route { id, pattern: pattern.to_string(), sink });
        (id, first)
    }

    /// Returns (pattern, last route for this pattern), or `None` if unknown.
    pub fn remove(&self, id: u64) -> Option<(String, bool)> {
        let mut routes = self.routes.lock().unwrap_or_else(|e| e.into_inner());
        let pos = routes.iter().position(|r| r.id == id)?;
        let route = routes.remove(pos);
        let last = !routes.iter().any(|r| r.pattern == route.pattern);
        Some((route.pattern, last))
    }

    /// Deliver to every matching route. Returns how many received it.
    pub fn dispatch(&self, msg: &InboundMessage) -> usize {
        let Some(dest) = msg.destination.as_ref().filter(|d| d.kind == DestKind::Topic) else {
            return 0;
        };
        let sinks: Vec<MessageSink> = {
            let routes = self.routes.lock().unwrap_or_else(|e| e.into_inner());
            routes.iter().filter(|r| matches(&r.pattern, &dest.name)).map(|r| r.sink.clone()).collect()
        };
        for sink in &sinks {
            sink(msg.clone());
        }
        sinks.len()
    }
}

/// Active topic subscription; dropping it unsubscribes.
pub struct Subscription {
    topic: String,
    on_drop: Option<Box<dyn FnOnce() + Send>>,
}

impl Subscription {
    pub fn new(topic: &str, on_drop: impl FnOnce() + Send + 'static) -> Self {
        Self { topic: topic.to_string(), on_drop: Some(Box::new(on_drop)) }
    }

    pub fn topic(&self) -> &str {
        &self.topic
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(f) = self.on_drop.take() {
            f();
        }
    }
}

impl std::fmt::Debug for Subscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Subscription").field("topic", &self.topic).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Destination;
    use std::sync::Arc;

    #[test]
    fn wildcard_matching() {
        assert!(matches("a/b/c", "a/b/c"));
        assert!(!matches("a/b/c", "a/b"));
        assert!(!matches("a/b", "a/b/c"));
        assert!(matches("a/*/c", "a/x/c"));
        assert!(!matches("a/*/c", "a/x/y/c"));
        assert!(matches("a/b*", "a/bcd"));
        assert!(!matches("a/b*", "a/xb"));
        assert!(matches("a/>", "a/b"));
        assert!(matches("a/>", "a/b/c/d"));
        assert!(!matches("a/>", "a"));
        assert!(matches(">", "x"));
        assert!(!matches("a/b>", "a/bc"), "`>` inside a level is literal");
        assert!(matches("it/주문/*", "it/주문/1"));
    }

    #[test]
    fn router_refcounts_and_dispatches() {
        let r = TopicRouter::default();
        let (tx, rx) = crossbeam_channel::unbounded();
        let tx2 = tx.clone();
        let (a, first_a) = r.add("t/>", Arc::new(move |m| tx.send(("a", m.payload)).unwrap()));
        let (b, first_b) = r.add("t/>", Arc::new(move |m| tx2.send(("b", m.payload)).unwrap()));
        assert!(first_a && !first_b);
        let mut m = InboundMessage::new("x".into());
        m.destination = Some(Destination::topic("t/1"));
        assert_eq!(r.dispatch(&m), 2);
        m.destination = Some(Destination::queue("t/1"));
        assert_eq!(r.dispatch(&m), 0, "queue messages are not routed");
        assert_eq!(rx.try_iter().count(), 2);
        assert_eq!(r.remove(a), Some(("t/>".into(), false)));
        assert_eq!(r.remove(b), Some(("t/>".into(), true)));
        assert_eq!(r.remove(b), None);
    }
}
