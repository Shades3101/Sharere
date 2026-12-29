//! What the window needs to rebuild itself. The window (and its web view,
//! the app's largest memory user) is destroyed when it's closed and
//! created again when it's opened; on loading it replays this journal
//! through the same code that handles live events.
//!
//! Kept small: per transfer only how it started, its latest progress, why
//! it is slow (if it is) and how it ended, for the last [`MAX_TRANSFERS`] transfers; plus pairing
//! requests still waiting for an answer.

use std::collections::VecDeque;

use serde::Serialize;
use serde_json::{json, Value};
use sharere_core::Event;

const MAX_TRANSFERS: usize = 50;

/// One message for the window, as it would have arrived live.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Entry {
    /// "event" (a core event), "text" (received text), or "send" (what a
    /// send from the window was, for "Try again").
    pub channel: &'static str,
    pub payload: Value,
}

#[derive(Debug, Default)]
struct TransferLog {
    id: String,
    send: Option<Value>,
    started: Option<Value>,
    progress: Option<Value>,
    slow: Option<Value>,
    text: Option<Value>,
    end: Option<Value>,
}

#[derive(Debug, Default)]
pub struct Journal {
    transfers: VecDeque<TransferLog>,
    /// Pairing requests not finished yet: (pair id, the event).
    pairing: Vec<(String, Value)>,
}

impl Journal {
    fn transfer(&mut self, id: &str) -> &mut TransferLog {
        if let Some(i) = self.transfers.iter().position(|t| t.id == id) {
            return &mut self.transfers[i];
        }
        if self.transfers.len() >= MAX_TRANSFERS {
            // Drop the oldest finished one (or else the oldest).
            let i = self.transfers.iter().position(|t| t.end.is_some()).unwrap_or(0);
            self.transfers.remove(i);
        }
        self.transfers.push_back(TransferLog { id: id.to_string(), ..Default::default() });
        self.transfers.back_mut().expect("just added")
    }

    fn known(&mut self, id: &str) -> Option<&mut TransferLog> {
        self.transfers.iter_mut().find(|t| t.id == id)
    }

    /// Notes a core event (as also sent to the window).
    pub fn record(&mut self, ev: &Event) {
        let Ok(value) = serde_json::to_value(ev) else { return };
        match ev {
            // (Again after an interruption: no longer interrupted.)
            Event::Started { transfer } => {
                let t = self.transfer(&transfer.id);
                t.started = Some(value);
                t.end = None;
            }
            Event::Progress { id, done, .. } => {
                if let Some(t) = self.known(id) {
                    // Data moving again ends a "reconnecting" spell.
                    let before = t.progress.as_ref().and_then(|p| p["done"].as_u64()).unwrap_or(0);
                    if *done > before && t.end.as_ref().is_some_and(|e| e["type"] == "reconnecting") {
                        t.end = None;
                    }
                    t.progress = Some(value);
                }
            }
            // The latest reason, or none once it's cleared.
            Event::Slow { id, here, there } => {
                if let Some(t) = self.known(id) {
                    t.slow = (here.is_some() || there.is_some()).then_some(value);
                }
            }
            Event::Reconnecting { id } | Event::Interrupted { id, .. } => {
                if let Some(t) = self.known(id) {
                    t.end = Some(value);
                }
            }
            // Only for transfers the window has seen start: an offer
            // declined before it began needs no row.
            Event::Completed { id, .. }
            | Event::Failed { id, .. }
            | Event::Cancelled { id }
            | Event::Declined { id, .. } => {
                if let Some(t) = self.known(id) {
                    t.end = Some(value);
                }
            }
            Event::PairCode { pair_id, .. } => self.pairing.push((pair_id.clone(), value)),
            Event::PairFinished { pair_id, .. } => self.pairing.retain(|(p, _)| p != pair_id),
            // Offers waiting for an answer come from `pending_offers`.
            _ => {}
        }
    }

    /// Notes received text (the "sharere://text" message).
    pub fn record_text(&mut self, id: &str, payload: Value) {
        self.transfer(id).text = Some(payload);
    }

    /// Notes a send started from the window, so "Try again" still works
    /// after the window was closed and opened again.
    pub fn record_send(&mut self, id: &str, device: &str, paths: &[String]) {
        self.transfer(id).send = Some(json!({ "id": id, "device": device, "paths": paths }));
    }

    /// Everything to replay, oldest first.
    pub fn replay(&self) -> Vec<Entry> {
        let mut out = Vec::new();
        for t in &self.transfers {
            let entries = [
                ("send", &t.send),
                ("event", &t.started),
                ("event", &t.progress),
                ("event", &t.slow),
                ("text", &t.text),
                ("event", &t.end),
            ];
            for (channel, v) in entries {
                if let Some(v) = v {
                    out.push(Entry { channel, payload: v.clone() });
                }
            }
        }
        out.extend(self.pairing.iter().map(|(_, v)| Entry { channel: "event", payload: v.clone() }));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sharere_core::{Direction, EndpointId, TransferInfo};

    fn peer() -> EndpointId {
        "5185d55e5173b96d37afc383f9906bd9e445c6e17cc710f0ebcfee377e060a98".parse().unwrap()
    }

    fn info(id: &str) -> TransferInfo {
        TransferInfo {
            id: id.into(),
            direction: Direction::Receive,
            peer: peer(),
            peer_name: "Work PC".into(),
            files: 1,
            folders: 0,
            total_bytes: 10,
            names: vec!["a.txt".into()],
            has_text: false,
        }
    }

    fn types(j: &Journal) -> Vec<String> {
        j.replay()
            .iter()
            .map(|e| match e.payload.get("type") {
                Some(t) => format!("{}:{}", e.channel, t.as_str().unwrap()),
                None => e.channel.to_string(),
            })
            .collect()
    }

    #[test]
    fn keeps_start_latest_progress_and_end() {
        let mut j = Journal::default();
        j.record_send("t1", "dev", &["/x/a.txt".into()]);
        j.record(&Event::Started { transfer: info("t1") });
        for done in [1, 5, 9] {
            j.record(&Event::Progress { id: "t1".into(), done, total: 10 });
        }
        j.record(&Event::Completed { id: "t1".into(), saved_to: vec![] });
        assert_eq!(types(&j), ["send", "event:started", "event:progress", "event:completed"]);
        assert_eq!(j.replay()[2].payload["done"], 9, "only the latest progress");
    }

    #[test]
    fn interruptions_end_when_the_transfer_continues() {
        let mut j = Journal::default();
        j.record(&Event::Started { transfer: info("t1") });
        j.record(&Event::Progress { id: "t1".into(), done: 4, total: 10 });
        j.record(&Event::Reconnecting { id: "t1".into() });
        assert_eq!(types(&j).last().unwrap(), "event:reconnecting");
        j.record(&Event::Progress { id: "t1".into(), done: 4, total: 10 });
        assert_eq!(types(&j).last().unwrap(), "event:reconnecting", "no new data yet");
        j.record(&Event::Progress { id: "t1".into(), done: 6, total: 10 });
        assert_eq!(types(&j).last().unwrap(), "event:progress");

        j.record(&Event::Interrupted { id: "t1".into(), reason: "lost".into() });
        assert_eq!(types(&j).last().unwrap(), "event:interrupted");
        j.record(&Event::Started { transfer: info("t1") });
        assert!(!types(&j).contains(&"event:interrupted".to_string()), "resumed");
    }

    #[test]
    fn the_latest_slow_reason_is_kept_until_cleared() {
        use sharere_core::proto::SlowReason;
        let mut j = Journal::default();
        j.record(&Event::Started { transfer: info("t1") });
        j.record(&Event::Progress { id: "t1".into(), done: 4, total: 10 });
        let weak = Some(SlowReason::WeakWifi { link_mbps: 30 });
        j.record(&Event::Slow { id: "t1".into(), here: None, there: weak });
        j.record(&Event::Slow { id: "t1".into(), here: weak, there: weak });
        assert_eq!(types(&j), ["event:started", "event:progress", "event:slow"]);
        assert_eq!(j.replay()[2].payload["here"]["weak_wifi"]["link_mbps"], 30);
        j.record(&Event::Slow { id: "t1".into(), here: None, there: None });
        assert_eq!(types(&j), ["event:started", "event:progress"]);
    }

    #[test]
    fn pairing_requests_last_until_finished() {
        let mut j = Journal::default();
        j.record(&Event::PairCode {
            pair_id: "p1".into(),
            peer: peer(),
            peer_name: "X".into(),
            code: "1".into(),
            remote: true,
        });
        assert_eq!(types(&j), ["event:pair_code"]);
        j.record(&Event::PairFinished { pair_id: "p1".into(), peer: peer(), success: true, error: None });
        assert!(j.replay().is_empty());
    }

    #[test]
    fn unknown_endings_and_old_transfers_are_dropped() {
        let mut j = Journal::default();
        j.record(&Event::Declined { id: "never-started".into(), reason: "no".into() });
        assert!(j.replay().is_empty());
        for i in 0..MAX_TRANSFERS + 10 {
            j.record(&Event::Started { transfer: info(&format!("t{i}")) });
            j.record(&Event::Completed { id: format!("t{i}"), saved_to: vec![] });
        }
        assert_eq!(j.transfers.len(), MAX_TRANSFERS);
        assert_eq!(j.transfers[0].id, "t10", "the oldest went first");
    }
}
