//! `ThreadMessageStore` (module 456874): the message count and the most recent message of each thread, for the
//! thread embed under a message ("N Messages ›") and the subtext of a thread row in the thread browser and the "All
//! Active Threads" modal. Fed by `most_recent_message` on the threads of READY and
//! GUILD_CREATE (`ev` in module 225123), `most_recent_messages` of THREAD_LIST_SYNC, and by MESSAGE_CREATE in a thread
//! it knows. Thread starter messages (type 21) are never kept.

use crate::{Id, Message, id};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// `A.lAJ.THREAD_STARTER_MESSAGE`.
const THREAD_STARTER_MESSAGE: u64 = 21;

/// The count stops here (`Math.min(e.count+1,1e5)`).
const MAX_COUNT: u64 = 100_000;

/// `l.A_`: the thread channel types (announcement, public, private).
fn is_thread_type(kind: u64) -> bool {
    (10..=12).contains(&kind)
}

#[derive(Debug, Default)]
struct Entry {
    guild: Id,
    parent: Id,
    /// `count`: the channel's `message_count` when the thread was first seen, then kept by this store.
    count: u64,
    latest: Option<Message>,
}

#[derive(Debug, Default)]
pub struct ThreadMessages {
    threads: HashMap<Id, Entry>,
    /// `f`: deleted message ids already taken off a count, so a delete seen twice counts once.
    deleted: HashSet<Id>,
}

impl ThreadMessages {
    /// `getMostRecentMessage`.
    pub fn most_recent_message(&self, thread: Id) -> Option<&Message> {
        self.threads
            .get(&thread)
            .and_then(|entry| entry.latest.as_ref())
    }

    /// `getCount`: how many messages the thread has, once the store knows it.
    pub fn count(&self, thread: Id) -> Option<u64> {
        self.threads.get(&thread).map(|entry| entry.count)
    }

    /// `N` (`LOAD_THREADS_SUCCESS`, `LOAD_ARCHIVED_THREADS_SUCCESS`): the threads of a fetched list are added when
    /// new. One the store already counts keeps its count: the list's `message_count` can be behind the gateway's.
    pub fn note_loaded(&mut self, guild: Option<Id>, threads: &Value) {
        for channel in threads.as_array().into_iter().flatten() {
            if id(&channel["id"]).is_some_and(|thread| !self.threads.contains_key(&thread)) {
                self.note(guild, channel);
            }
        }
    }

    /// `p` with `S`: a thread channel adds its entry when new, and takes the channel's `message_count` when it has
    /// one.
    fn note(&mut self, guild: Option<Id>, channel: &Value) -> Option<Id> {
        if !channel["type"].as_u64().is_some_and(is_thread_type) {
            return None;
        }
        let thread = id(&channel["id"])?;
        let entry = self.threads.entry(thread).or_insert_with(|| Entry {
            guild: guild.or_else(|| id(&channel["guild_id"])).unwrap_or(0),
            parent: id(&channel["parent_id"]).unwrap_or(0),
            count: 0,
            latest: None,
        });
        if let Some(count) = channel["message_count"].as_u64() {
            entry.count = count;
        }
        // `S`: a thread whose `last_message_id` differs from the stored message forgets it.
        if let (Some(last), Some(known)) = (id(&channel["last_message_id"]), entry.latest.as_ref())
            && known.id != last
        {
            entry.latest = None;
        }
        Some(thread)
    }

    /// `g`: the message of a thread, unless it is the starter message.
    fn set_latest(&mut self, thread: Id, message: &Value) {
        if message["type"].as_u64() == Some(THREAD_STARTER_MESSAGE) {
            return;
        }
        let Some(message) = Message::from_value(message) else {
            return;
        };
        if let Some(entry) = self.threads.get_mut(&thread) {
            entry.latest = Some(message);
        }
    }

    /// `MESSAGE_CREATE` in a known thread: one more message, now the latest. The thread's starter message (type 21)
    /// and a forum post's first message (whose id is the thread's) are not counted.
    fn message_created(&mut self, thread: Id, message: &Value) {
        if message["type"].as_u64() == Some(THREAD_STARTER_MESSAGE)
            || id(&message["id"]) == Some(thread)
        {
            return;
        }
        let Some(entry) = self.threads.get_mut(&thread) else {
            return;
        };
        entry.count = (entry.count + 1).min(MAX_COUNT);
        self.set_latest(thread, message);
    }

    /// `MESSAGE_DELETE` and `MESSAGE_DELETE_BULK`: each message not deleted before, other than the thread's own first
    /// one, takes one off the count; the latest message goes when it is one of them.
    fn messages_deleted(&mut self, thread: Id, ids: &[Id]) {
        let Some(entry) = self.threads.get_mut(&thread) else {
            return;
        };
        if entry
            .latest
            .as_ref()
            .is_some_and(|latest| ids.contains(&latest.id))
        {
            entry.latest = None;
        }
        let mut removed = 0;
        for &message in ids {
            if message != thread && self.deleted.insert(message) {
                removed += 1;
            }
        }
        entry.count = entry.count.saturating_sub(removed);
    }

    fn note_all(&mut self, guild: Option<Id>, threads: &Value) {
        for channel in threads.as_array().into_iter().flatten() {
            if let Some(thread) = self.note(guild, channel)
                && channel["most_recent_message"].is_object()
            {
                self.set_latest(thread, &channel["most_recent_message"]);
            }
        }
    }

    pub fn dispatch(&mut self, name: &str, data: &Value) {
        match name {
            "READY" => {
                self.threads.clear();
                self.deleted.clear();
                for guild in data["guilds"].as_array().into_iter().flatten() {
                    self.note_all(id(&guild["id"]), &guild["threads"]);
                }
            }
            "GUILD_CREATE" => self.note_all(id(&data["id"]), &data["threads"]),
            "GUILD_DELETE" => {
                if let Some(guild) = id(&data["id"]) {
                    self.threads.retain(|_, entry| entry.guild != guild);
                }
            }
            "CHANNEL_DELETE" => {
                if let Some(parent) = id(&data["id"]) {
                    self.threads.retain(|_, entry| entry.parent != parent);
                }
            }
            "THREAD_CREATE" | "THREAD_UPDATE" => {
                self.note(None, data);
            }
            "THREAD_LIST_SYNC" => {
                let guild = id(&data["guild_id"]);
                for channel in data["threads"].as_array().into_iter().flatten() {
                    self.note(guild, channel);
                }
                for message in data["most_recent_messages"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    if let Some(thread) = id(&message["channel_id"]) {
                        self.set_latest(thread, message);
                    }
                }
            }
            "THREAD_DELETE" => {
                if let Some(thread) = id(&data["id"]) {
                    self.threads.remove(&thread);
                }
            }
            "MESSAGE_CREATE" => {
                if let Some(thread) = id(&data["channel_id"]) {
                    self.message_created(thread, data);
                }
            }
            "MESSAGE_DELETE" => {
                if let (Some(thread), Some(message)) = (id(&data["channel_id"]), id(&data["id"])) {
                    self.messages_deleted(thread, &[message]);
                }
            }
            "MESSAGE_DELETE_BULK" => {
                if let Some(thread) = id(&data["channel_id"]) {
                    let ids: Vec<Id> = data["ids"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(id)
                        .collect();
                    self.messages_deleted(thread, &ids);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn message(channel: &str, id: &str, kind: u64, content: &str) -> Value {
        json!({"id": id, "channel_id": channel, "content": content, "timestamp": "2026-11-07T18:58:00.000000+00:00",
               "type": kind, "flags": 0, "author": {"id": "10", "username": "me", "discriminator": "0"}})
    }

    #[test]
    fn the_latest_message_follows_the_gateway() {
        let mut store = ThreadMessages::default();
        store.dispatch(
            "GUILD_CREATE",
            &json!({"id": "1", "threads": [{"id": "50", "type": 11, "parent_id": "2", "last_message_id": "60",
                "most_recent_message": message("50", "60", 0, "hi")}]}),
        );
        assert_eq!(
            store.most_recent_message(50).map(|m| m.content.as_str()),
            Some("hi")
        );
        // The starter message never replaces it.
        store.dispatch(
            "MESSAGE_CREATE",
            &message("50", "61", THREAD_STARTER_MESSAGE, "start"),
        );
        assert_eq!(store.most_recent_message(50).map(|m| m.id), Some(60));
        store.dispatch("MESSAGE_CREATE", &message("50", "62", 0, "next"));
        assert_eq!(store.most_recent_message(50).map(|m| m.id), Some(62));
        // A channel that is not a known thread is ignored.
        store.dispatch("MESSAGE_CREATE", &message("9", "63", 0, "x"));
        assert!(store.most_recent_message(9).is_none());
        // THREAD_UPDATE with a newer `last_message_id` forgets the stored message.
        store.dispatch(
            "THREAD_UPDATE",
            &json!({"id": "50", "type": 11, "parent_id": "2", "guild_id": "1", "last_message_id": "70"}),
        );
        assert!(store.most_recent_message(50).is_none());
        store.dispatch(
            "THREAD_LIST_SYNC",
            &json!({"guild_id": "1", "threads": [{"id": "50", "type": 11, "parent_id": "2"}],
                "most_recent_messages": [message("50", "71", 0, "sync")]}),
        );
        assert_eq!(
            store.most_recent_message(50).map(|m| m.content.as_str()),
            Some("sync")
        );
        store.dispatch("THREAD_DELETE", &json!({"id": "50"}));
        assert!(store.most_recent_message(50).is_none());
    }

    #[test]
    fn the_count_follows_the_gateway_and_a_fetched_list_does_not_set_it_back() {
        let mut store = ThreadMessages::default();
        store.dispatch(
            "THREAD_CREATE",
            &json!({"id": "50", "type": 11, "parent_id": "2", "guild_id": "1", "message_count": 0}),
        );
        assert_eq!(store.count(50), Some(0));
        for (id, kind) in [("61", 0), ("62", 19), ("63", 0)] {
            store.dispatch("MESSAGE_CREATE", &message("50", id, kind, "m"));
        }
        // The starter message is not one of them.
        store.dispatch(
            "MESSAGE_CREATE",
            &message("50", "64", THREAD_STARTER_MESSAGE, "start"),
        );
        assert_eq!(store.count(50), Some(3));
        // A thread list fetched later says 2: the store keeps its own count (`N` adds only new threads).
        store.note_loaded(
            Some(1),
            &json!([{"id": "50", "type": 11, "parent_id": "2", "message_count": 2},
                    {"id": "51", "type": 11, "parent_id": "2", "message_count": 7}]),
        );
        assert_eq!((store.count(50), store.count(51)), (Some(3), Some(7)));
        // A delete takes one off once, however often it arrives; a bulk delete takes each new one.
        store.dispatch("MESSAGE_DELETE", &json!({"id": "61", "channel_id": "50"}));
        store.dispatch("MESSAGE_DELETE", &json!({"id": "61", "channel_id": "50"}));
        assert_eq!(store.count(50), Some(2));
        store.dispatch(
            "MESSAGE_DELETE_BULK",
            &json!({"ids": ["61", "62"], "channel_id": "50"}),
        );
        assert_eq!(store.count(50), Some(1));
        // THREAD_UPDATE with a `message_count` sets it, as `S` does.
        store.dispatch(
            "THREAD_UPDATE",
            &json!({"id": "50", "type": 11, "parent_id": "2", "guild_id": "1", "message_count": 9}),
        );
        assert_eq!(store.count(50), Some(9));
        // A message in a thread the store does not know is not counted.
        store.dispatch("MESSAGE_CREATE", &message("9", "70", 0, "x"));
        assert_eq!(store.count(9), None);
    }
}
