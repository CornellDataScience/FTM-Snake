//! Who is primary and who is backup. Membership changes only when a game
//! server pings or a browser asks who the primary is. Nothing is pushed.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::json;

/// How long a primary may go without a ping before its backup takes over.
pub const PRIMARY_SILENCE: Duration = Duration::from_millis(500);

const NO_PRIMARY: &str = "no primary";
const VIEW_FULL: &str = "view is full";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub id: String,
    pub url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Primary,
    Backup,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewReply {
    pub viewnum: u64,
    pub role: Role,
    pub primary: Member,
    pub backup: Option<Member>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contact {
    pub viewnum: u64,
    pub url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewError {
    Full,
    NoPrimary,
    MissingId,
    MissingUrl,
}

#[derive(Debug)]
struct Seat {
    member: Member,
    last_seen: Instant,
}

/// Registered primary and backup. Callers pass the time, so nothing waits on a clock.
#[derive(Debug)]
pub struct View {
    viewnum: u64,
    primary: Option<Seat>,
    backup: Option<Seat>,
}

impl Default for View {
    fn default() -> Self {
        Self::new()
    }
}

impl View {
    pub fn new() -> Self {
        Self {
            viewnum: 0,
            primary: None,
            backup: None,
        }
    }

    /// Registers or refreshes a game server. The first id is primary, the next
    /// empty slot is backup, and a third id is rejected.
    pub fn ping(&mut self, id: &str, url: &str, now: Instant) -> Result<ViewReply, ViewError> {
        let id = id.trim();
        let url = url.trim();
        if id.is_empty() {
            return Err(ViewError::MissingId);
        }
        if url.is_empty() {
            return Err(ViewError::MissingUrl);
        }
        self.expire(now);
        if refresh(&mut self.primary, id, url, now) {
            return Ok(self.reply(Role::Primary));
        }
        if refresh(&mut self.backup, id, url, now) {
            return Ok(self.reply(Role::Backup));
        }
        let seat = Seat {
            member: Member {
                id: id.to_string(),
                url: url.to_string(),
            },
            last_seen: now,
        };
        if self.primary.is_none() {
            self.install_primary(seat);
            return Ok(self.reply(Role::Primary));
        }
        if self.backup.is_none() {
            self.backup = Some(seat);
            return Ok(self.reply(Role::Backup));
        }
        Err(ViewError::Full)
    }

    /// The primary a browser should open. Promotes a silent primary first.
    pub fn contact(&mut self, now: Instant) -> Result<Contact, ViewError> {
        self.expire(now);
        self.primary
            .as_ref()
            .map(|seat| Contact {
                viewnum: self.viewnum,
                url: seat.member.url.clone(),
            })
            .ok_or(ViewError::NoPrimary)
    }

    pub fn handle_message(&mut self, text: &str, now: Instant) -> String {
        let incoming = match serde_json::from_str::<Incoming>(text) {
            Ok(incoming) => incoming,
            Err(_) => return error_json("invalid message"),
        };
        match incoming {
            Incoming::Ping { id, url } => match self.ping(&id, &url, now) {
                Ok(reply) => view_json(&reply),
                Err(error) => error_json(error_text(error)),
            },
            Incoming::Primary => match self.contact(now) {
                Ok(contact) => contact_json(&contact),
                Err(error) => error_json(error_text(error)),
            },
        }
    }

    fn expire(&mut self, now: Instant) {
        if !self.primary.as_ref().is_some_and(|seat| silent(seat, now)) {
            return;
        }
        self.primary = None;
        if let Some(backup) = self.backup.take()
            && !silent(&backup, now)
        {
            self.install_primary(backup);
        }
    }

    fn install_primary(&mut self, seat: Seat) {
        self.viewnum += 1;
        self.primary = Some(seat);
    }

    fn reply(&self, role: Role) -> ViewReply {
        ViewReply {
            viewnum: self.viewnum,
            role,
            primary: self
                .primary
                .as_ref()
                .expect("a view reply has a primary")
                .member
                .clone(),
            backup: self.backup.as_ref().map(|seat| seat.member.clone()),
        }
    }
}

fn refresh(slot: &mut Option<Seat>, id: &str, url: &str, now: Instant) -> bool {
    let Some(seat) = slot else {
        return false;
    };
    if seat.member.id != id {
        return false;
    }
    seat.member.url = url.to_string();
    seat.last_seen = now;
    true
}

fn silent(seat: &Seat, now: Instant) -> bool {
    now.saturating_duration_since(seat.last_seen) > PRIMARY_SILENCE
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Incoming {
    Ping { id: String, url: String },
    Primary,
}

fn view_json(reply: &ViewReply) -> String {
    json!({
        "type": "view",
        "viewnum": reply.viewnum,
        "role": reply.role,
        "primary": reply.primary,
        "backup": reply.backup,
    })
    .to_string()
}

fn contact_json(contact: &Contact) -> String {
    json!({
        "type": "contact",
        "viewnum": contact.viewnum,
        "url": contact.url,
    })
    .to_string()
}

fn error_json(message: &str) -> String {
    json!({
        "type": "error",
        "message": message,
    })
    .to_string()
}

fn error_text(error: ViewError) -> &'static str {
    match error {
        ViewError::Full => VIEW_FULL,
        ViewError::NoPrimary => NO_PRIMARY,
        ViewError::MissingId => "id is required",
        ViewError::MissingUrl => "url is required",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const URL_1: &str = "ws://127.0.0.1:8080";
    const URL_2: &str = "ws://127.0.0.1:8081";
    const URL_3: &str = "ws://127.0.0.1:8082";

    fn at(base: Instant, millis: u64) -> Instant {
        base + Duration::from_millis(millis)
    }

    #[test]
    fn first_registrant_is_primary_and_second_is_backup() {
        let mut view = View::new();
        let now = Instant::now();
        let primary = view.ping("s1", URL_1, now).unwrap();
        assert_eq!(primary.viewnum, 1);
        assert_eq!(primary.role, Role::Primary);
        assert_eq!(primary.primary.id, "s1");
        assert_eq!(primary.primary.url, URL_1);
        assert!(primary.backup.is_none());

        let backup = view.ping("s2", URL_2, now).unwrap();
        assert_eq!(backup.viewnum, 1);
        assert_eq!(backup.role, Role::Backup);
        assert_eq!(backup.primary.id, "s1");
        assert_eq!(
            backup.backup,
            Some(Member {
                id: "s2".into(),
                url: URL_2.into(),
            })
        );
    }

    #[test]
    fn a_third_registrant_is_rejected_without_changing_the_view() {
        let mut view = View::new();
        let now = Instant::now();
        view.ping("s1", URL_1, now).unwrap();
        view.ping("s2", URL_2, now).unwrap();
        assert_eq!(view.ping("s3", URL_3, now), Err(ViewError::Full));
        let contact = view.contact(now).unwrap();
        assert_eq!(contact.viewnum, 1);
        assert_eq!(contact.url, URL_1);
    }

    #[test]
    fn a_silent_primary_is_promoted_and_the_backup_slot_opens() {
        let mut view = View::new();
        let start = Instant::now();
        view.ping("s1", URL_1, start).unwrap();
        view.ping("s2", URL_2, start).unwrap();
        view.ping("s2", URL_2, at(start, 400)).unwrap();

        let still = view.contact(at(start, 500)).unwrap();
        assert_eq!(still.url, URL_1);
        assert_eq!(still.viewnum, 1);

        let promoted = view.contact(at(start, 501)).unwrap();
        assert_eq!(promoted.url, URL_2);
        assert_eq!(promoted.viewnum, 2);

        let filled = view.ping("s3", URL_3, at(start, 501)).unwrap();
        assert_eq!(filled.role, Role::Backup);
        assert_eq!(filled.viewnum, 2);
        assert_eq!(filled.primary.url, URL_2);
        assert_eq!(filled.backup.unwrap().id, "s3");
    }

    #[test]
    fn refreshing_the_primary_keeps_its_role_and_viewnum() {
        let mut view = View::new();
        let start = Instant::now();
        view.ping("s1", URL_1, start).unwrap();
        view.ping("s2", URL_2, start).unwrap();
        let refreshed = view
            .ping("s1", "ws://127.0.0.1:9090", at(start, 499))
            .unwrap();
        assert_eq!(refreshed.role, Role::Primary);
        assert_eq!(refreshed.viewnum, 1);
        assert_eq!(refreshed.primary.url, "ws://127.0.0.1:9090");
        let contact = view.contact(at(start, 499 + 500)).unwrap();
        assert_eq!(contact.url, "ws://127.0.0.1:9090");
        assert_eq!(contact.viewnum, 1);
    }

    #[test]
    fn an_old_primary_returns_as_backup_without_a_new_view() {
        let mut view = View::new();
        let start = Instant::now();
        view.ping("s1", URL_1, start).unwrap();
        view.ping("s2", URL_2, at(start, 400)).unwrap();
        let promoted = view.ping("s2", URL_2, at(start, 501)).unwrap();
        assert_eq!(promoted.role, Role::Primary);
        assert_eq!(promoted.viewnum, 2);
        assert!(promoted.backup.is_none());

        let returned = view.ping("s1", URL_1, at(start, 501)).unwrap();
        assert_eq!(returned.role, Role::Backup);
        assert_eq!(returned.viewnum, 2);
        assert_eq!(returned.primary.id, "s2");
    }

    #[test]
    fn viewnum_only_increases() {
        let mut view = View::new();
        let start = Instant::now();
        let mut seen = Vec::new();
        seen.push(view.ping("s1", URL_1, start).unwrap().viewnum);
        seen.push(view.ping("s2", URL_2, start).unwrap().viewnum);
        assert!(view.ping("s3", URL_3, start).is_err());
        seen.push(view.contact(start).unwrap().viewnum);
        seen.push(view.ping("s1", URL_1, at(start, 100)).unwrap().viewnum);
        seen.push(view.ping("s2", URL_2, at(start, 450)).unwrap().viewnum);
        seen.push(view.contact(at(start, 601)).unwrap().viewnum);
        seen.push(view.ping("s1", URL_1, at(start, 601)).unwrap().viewnum);
        assert!(seen.windows(2).all(|pair| pair[0] <= pair[1]));
        assert!(seen.windows(2).any(|pair| pair[0] < pair[1]));
        assert_eq!(seen.first().copied(), Some(1));
    }

    #[test]
    fn both_silent_leaves_the_next_registrant_as_primary() {
        let mut view = View::new();
        let start = Instant::now();
        view.ping("s1", URL_1, start).unwrap();
        view.ping("s2", URL_2, start).unwrap();
        assert_eq!(
            view.contact(at(start, 501)).unwrap_err(),
            ViewError::NoPrimary
        );
        let next = view.ping("s3", URL_3, at(start, 501)).unwrap();
        assert_eq!(next.role, Role::Primary);
        assert_eq!(next.primary.id, "s3");
        assert!(next.backup.is_none());
        assert!(next.viewnum > 1);
    }

    #[test]
    fn wire_replies_match_the_view_contract() {
        let mut view = View::new();
        let now = Instant::now();
        assert_eq!(
            serde_json::from_str::<Value>(&view.handle_message(r#"{"type":"primary"}"#, now))
                .unwrap(),
            json!({"type": "error", "message": "no primary"})
        );

        let ping = view.handle_message(
            r#"{"type":"ping","id":"s1","url":"ws://127.0.0.1:8080"}"#,
            now,
        );
        assert_eq!(
            serde_json::from_str::<Value>(&ping).unwrap(),
            json!({
                "type": "view",
                "viewnum": 1,
                "role": "primary",
                "primary": {"id": "s1", "url": "ws://127.0.0.1:8080"},
                "backup": null
            })
        );

        let backup = view.handle_message(
            r#"{"type":"ping","id":"s2","url":"ws://127.0.0.1:8081"}"#,
            now,
        );
        let backup: Value = serde_json::from_str(&backup).unwrap();
        assert_eq!(backup["role"], "backup");
        assert_eq!(backup["viewnum"], 1);
        assert_eq!(backup["backup"]["id"], "s2");

        assert_eq!(
            serde_json::from_str::<Value>(&view.handle_message(r#"{"type":"primary"}"#, now))
                .unwrap(),
            json!({"type": "contact", "viewnum": 1, "url": "ws://127.0.0.1:8080"})
        );

        let rejected = view.handle_message(
            r#"{"type":"ping","id":"s3","url":"ws://127.0.0.1:8082"}"#,
            now,
        );
        assert_eq!(
            serde_json::from_str::<Value>(&rejected).unwrap()["message"],
            VIEW_FULL
        );
        assert_eq!(
            serde_json::from_str::<Value>(&view.handle_message("not json", now)).unwrap(),
            json!({"type": "error", "message": "invalid message"})
        );
    }
}
