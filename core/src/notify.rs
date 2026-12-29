//! Powiadomienia między sesjami (0.12.0, 24e): `LISTEN`, `UNLISTEN`, `NOTIFY` i `pg_notify`. Jedna sesja mówi „w kanale `zamowienia`
//! coś się stało”, a wszystkie, które go słuchają, dostają krótki tekst. Działa w jednym procesie (i przez serwer), bo tylko on ma bazę.
//!
//! Jak w PostgreSQL wszystko należy do transakcji: `NOTIFY` i `LISTEN` czekają na commit, rollback i powrót do savepointu je cofają,
//! a to samo powiadomienie wysłane w transakcji dwa razy przychodzi raz. Kolejność powiadomień to kolejność commitów: kto ma coś do
//! ogłoszenia, bierze przed commitem [`Turn`] i oddaje go dopiero po ogłoszeniu. Nic nie trafia do pliku.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;

use crate::cache::lock;
use crate::error::{Result, sql_err};
use crate::sql::{Statement, current_session};
use crate::sync::atomic::{AtomicBool, Ordering};
use crate::sync::{Arc, Condvar, Mutex, MutexGuard, now};

/// Limity PostgreSQL: nazwa kanału krótsza niż 64 B, treść krótsza niż 8000 B.
const MAX_CHANNEL: usize = 64;
const MAX_PAYLOAD: usize = 8000;

/// Tyle bajtów może czekać na sesję, która słucha, ale nie odbiera. Potem `NOTIFY` do jej kanału jest błędem, jak w PostgreSQL.
const MAX_WAITING: usize = 64 << 20;

/// A notification received by a session via [`Session::notifications`](crate::Session::notifications).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Notification {
    /// Channel name.
    pub channel: String,
    /// Notification payload (empty if omitted in `NOTIFY`).
    pub payload: String,
}

/// Kto czego słucha w jednej bazie.
#[derive(Debug, Default)]
pub(crate) struct Hub {
    listeners: Mutex<HashMap<String, Vec<Arc<Inbox>>>>,
    /// Trzymane od commitu do ogłoszenia, więc powiadomienia idą w kolejności commitów.
    order: Mutex<()>,
}

#[derive(Debug, Default)]
struct Waiting {
    queue: VecDeque<Notification>,
    bytes: usize,
}

/// Skrzynka jednej sesji.
#[derive(Debug, Default)]
pub(crate) struct Inbox {
    waiting: Mutex<Waiting>,
    arrived: Condvar,
    /// Trwa blok transakcji: powiadomienia czekają do jego końca, jak w PostgreSQL.
    in_block: AtomicBool,
}

impl Inbox {
    fn put(&self, n: Notification) {
        let mut w = lock(&self.waiting);
        w.bytes += n.channel.len() + n.payload.len() + size_of::<Notification>();
        w.queue.push_back(n);
        drop(w);
        self.arrived.notify_all();
    }

    /// Wszystko, co przyszło; gdy nic, czeka najwyżej `wait`.
    pub(crate) fn take(&self, wait: Duration) -> Vec<Notification> {
        let end = now().checked_add(wait);
        let mut w = lock(&self.waiting);
        loop {
            if !w.queue.is_empty() && !self.in_block.load(Ordering::Relaxed) {
                w.bytes = 0;
                return std::mem::take(&mut w.queue).into();
            }
            let left = end.map_or(Duration::from_secs(3600), |e| e.saturating_duration_since(now()));
            if left.is_zero() {
                return Vec::new();
            }
            w = self.arrived.wait_timeout(w, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

/// Zmiana listy kanałów czekająca na commit.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Change {
    Listen(String),
    Unlisten(String),
    UnlistenAll,
}

type Message = (Arc<str>, Arc<str>);

#[derive(Debug, Default)]
struct Pending {
    changes: Vec<Change>,
    messages: Vec<Message>,
    /// To samo co `messages`: powtórzone powiadomienie jest wysyłane raz.
    known: HashSet<Message>,
}

/// Powiadomienia i kanały jednej sesji. Końcem słuchania jest koniec tej wartości.
#[derive(Debug, Default)]
pub(crate) struct Notifier {
    hub: std::sync::OnceLock<Arc<Hub>>,
    inbox: Arc<Inbox>,
    channels: Mutex<Vec<String>>,
    pending: Mutex<Pending>,
    /// Czy `pending` coś zawiera; zwykły commit sprawdza tylko to.
    any: AtomicBool,
}

/// Stan w chwili savepointu.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Mark {
    changes: usize,
    messages: usize,
}

/// Kolej na ogłoszenie: bierz przed commitem, a po udanym commicie wołaj [`Turn::publish`].
#[must_use]
pub(crate) struct Turn<'a> {
    notifier: &'a Notifier,
    hub: &'a Hub,
    _order: MutexGuard<'a, ()>,
}

impl Notifier {
    pub(crate) fn belongs_to(&self, hub: &Arc<Hub>) {
        let _ = self.hub.set(hub.clone());
    }

    pub(crate) fn inbox(&self) -> Arc<Inbox> {
        self.inbox.clone()
    }

    pub(crate) fn channels(&self) -> Vec<String> {
        lock(&self.channels).clone()
    }

    pub(crate) fn change(&self, c: Change) -> Result<()> {
        if let Change::Listen(name) | Change::Unlisten(name) = &c {
            check_channel(name)?;
        }
        lock(&self.pending).changes.push(c);
        self.any.store(true, Ordering::Relaxed);
        Ok(())
    }

    pub(crate) fn notify(&self, channel: &str, payload: &str) -> Result<()> {
        check_channel(channel)?;
        if payload.len() >= MAX_PAYLOAD {
            return Err(sql_err("22023", "payload string too long"));
        }
        let full = |inbox: &Arc<Inbox>| lock(&inbox.waiting).bytes >= MAX_WAITING;
        if self.hub.get().is_some_and(|h| lock(&h.listeners).get(channel).is_some_and(|l| l.iter().any(full))) {
            return Err(sql_err("54000", "too many notifications in the NOTIFY queue"));
        }
        let message: Message = (channel.into(), payload.into());
        let mut p = lock(&self.pending);
        if p.known.insert(message.clone()) {
            p.messages.push(message);
            self.any.store(true, Ordering::Relaxed);
        }
        Ok(())
    }

    pub(crate) fn begin_block(&self) {
        self.inbox.in_block.store(true, Ordering::Relaxed);
    }

    pub(crate) fn end_block(&self, commit: bool) {
        self.end(commit);
        self.inbox.in_block.store(false, Ordering::Relaxed);
        if !lock(&self.channels).is_empty() {
            drop(lock(&self.inbox.waiting)); // kto właśnie sprawdził `in_block`, ten już czeka i usłyszy
            self.inbox.arrived.notify_all();
        }
    }

    pub(crate) fn in_block(&self) -> bool {
        self.inbox.in_block.load(Ordering::Relaxed)
    }

    /// Koniec instrukcji; poza blokiem transakcji jest też jej końcem. `ok` = instrukcja się udała.
    #[inline]
    pub(crate) fn end_statement(&self, ok: bool) {
        if self.any.load(Ordering::Relaxed) && !self.in_block() {
            self.end(ok);
        }
    }

    fn end(&self, commit: bool) {
        match self.turn() {
            Some(t) if commit => t.publish(),
            Some(_) => self.restore(Mark::default()),
            None => {}
        }
    }

    /// `None` = nie ma czego ogłaszać.
    pub(crate) fn turn(&self) -> Option<Turn<'_>> {
        if !self.any.load(Ordering::Relaxed) {
            return None;
        }
        let hub = self.hub.get()?;
        Some(Turn { notifier: self, hub, _order: lock(&hub.order) })
    }

    pub(crate) fn mark(&self) -> Mark {
        if !self.any.load(Ordering::Relaxed) {
            return Mark::default();
        }
        let p = lock(&self.pending);
        Mark { changes: p.changes.len(), messages: p.messages.len() }
    }

    /// Zapomina wszystko, co czeka od chwili `mark`.
    pub(crate) fn restore(&self, mark: Mark) {
        if !self.any.load(Ordering::Relaxed) {
            return;
        }
        let mut p = lock(&self.pending);
        let p = &mut *p;
        p.changes.truncate(mark.changes);
        for m in p.messages.drain(mark.messages.min(p.messages.len())..) {
            p.known.remove(&m);
        }
        self.any.store(!p.changes.is_empty() || !p.messages.is_empty(), Ordering::Relaxed);
    }
}

impl Turn<'_> {
    /// Transakcja jest zatwierdzona: najpierw zmiany listy kanałów, potem powiadomienia (sesja dostaje też własne).
    pub(crate) fn publish(self) {
        let pending = std::mem::take(&mut *lock(&self.notifier.pending));
        self.notifier.any.store(false, Ordering::Relaxed);
        let mut listeners = lock(&self.hub.listeners);
        if !pending.changes.is_empty() {
            let inbox = &self.notifier.inbox;
            let mut channels = lock(&self.notifier.channels);
            for c in pending.changes {
                match c {
                    Change::Listen(name) if channels.contains(&name) => {}
                    Change::Listen(name) => {
                        listeners.entry(name.clone()).or_default().push(inbox.clone());
                        channels.push(name);
                    }
                    Change::Unlisten(name) => {
                        channels.retain(|c| *c != name);
                        forget(&mut listeners, &name, inbox);
                    }
                    Change::UnlistenAll => channels.drain(..).for_each(|name| forget(&mut listeners, &name, inbox)),
                }
            }
        }
        for (channel, payload) in &pending.messages {
            for inbox in listeners.get(&**channel).into_iter().flatten() {
                inbox.put(Notification { channel: channel.to_string(), payload: payload.to_string() });
            }
        }
    }
}

fn forget(listeners: &mut HashMap<String, Vec<Arc<Inbox>>>, channel: &str, inbox: &Arc<Inbox>) {
    if let Some(list) = listeners.get_mut(channel) {
        list.retain(|i| !Arc::ptr_eq(i, inbox));
        if list.is_empty() {
            listeners.remove(channel);
        }
    }
}

impl Drop for Notifier {
    fn drop(&mut self) {
        let Some(hub) = self.hub.get() else { return };
        let channels = std::mem::take(&mut *lock(&self.channels));
        if !channels.is_empty() {
            let mut listeners = lock(&hub.listeners);
            channels.iter().for_each(|name| forget(&mut listeners, name, &self.inbox));
        }
    }
}

fn check_channel(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(sql_err("22023", "channel name cannot be empty"));
    }
    if name.len() >= MAX_CHANNEL {
        return Err(sql_err("22023", "channel name too long"));
    }
    Ok(())
}

/// Wykonuje `f` na powiadomieniach sesji, której instrukcja właśnie działa.
pub(crate) fn with_session<T>(what: &str, f: impl FnOnce(&Notifier) -> Result<T>) -> Result<T> {
    let session = current_session().ok_or_else(|| no_session(what))?;
    f(&session.notifier)
}

pub(crate) fn no_session(what: &str) -> crate::Error {
    sql_err("0A000", format!("{what} requires a session: execute it through Db::session()"))
}

/// `LISTEN`, `UNLISTEN`, `NOTIFY`.
pub(crate) fn run(n: &Notifier, stmt: &Statement) -> Result<()> {
    match stmt {
        Statement::Listen(channel) => n.change(Change::Listen(channel.clone())),
        Statement::Unlisten(Some(channel)) => n.change(Change::Unlisten(channel.clone())),
        Statement::Unlisten(None) => n.change(Change::UnlistenAll),
        Statement::Notify { channel, payload } => n.notify(channel, payload),
        _ => Err(sql_err("XX000", "not a notification statement")),
    }
}
