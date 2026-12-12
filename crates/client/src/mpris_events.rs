//! Wake the bridge when an MPRIS player changes state.
//!
//! Polling alone leaves pause, seek, and track changes stale for up to
//! `poll_seconds`. This watches the session bus for the MPRIS signals that
//! matter and sends a wake-up to the main loop. The periodic poll stays as a
//! safety net for players that do not emit signals reliably.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::thread;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use dbus::blocking::Connection;
use dbus::message::{MatchRule, Message};

const PLAYER_PATH: &str = "/org/mpris/MediaPlayer2";
const MPRIS_PREFIX: &str = "org.mpris.MediaPlayer2";
/// Coalesce a burst of signals (metadata changes emit several at once) and
/// cap signal-driven polls at roughly five per second.
const COALESCE: Duration = Duration::from_millis(200);

pub enum Wake {
    /// One or more player signals arrived.
    Signal,
    /// The wait timed out; poll as usual.
    Timeout,
    /// The watcher thread exited; fall back to polling only.
    Closed,
}

pub struct SignalWatcher {
    rx: Receiver<()>,
}

impl SignalWatcher {
    pub fn start() -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("mpris-signals".to_string())
            .spawn(move || {
                let result = watch(tx, &ready_tx);
                if let Err(error) = result {
                    // Report setup failures to `start`; after startup the
                    // main loop notices the closed channel and falls back to
                    // polling.
                    let _ = ready_tx.send(Err(format!("{error:#}")));
                    eprintln!("nowplaying: MPRIS signal watcher stopped: {error:#}");
                }
            })
            .context("cannot spawn the MPRIS signal watcher")?;

        // Wait for the connection and match rules, so a caller that sends a
        // signal right after `start` cannot race the subscription.
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(Self { rx }),
            Ok(Err(message)) => Err(anyhow!("cannot watch MPRIS signals: {message}")),
            Err(_) => Err(anyhow!(
                "timed out while setting up the MPRIS signal watcher"
            )),
        }
    }

    pub fn wait(&self, timeout: Duration) -> Wake {
        match self.rx.recv_timeout(timeout) {
            Ok(()) => {
                // A metadata change can emit several signals in a row. Let the
                // burst settle, drain it, and then poll once.
                thread::sleep(COALESCE);
                while self.rx.try_recv().is_ok() {}
                Wake::Signal
            }
            Err(RecvTimeoutError::Timeout) => Wake::Timeout,
            Err(RecvTimeoutError::Disconnected) => Wake::Closed,
        }
    }
}

fn watch(tx: Sender<()>, ready: &SyncSender<Result<(), String>>) -> Result<()> {
    let connection = Connection::new_session().context("cannot connect to the session bus")?;

    subscribe(
        &connection,
        MatchRule::new_signal("org.mpris.MediaPlayer2.Player", "Seeked").with_path(PLAYER_PATH),
        tx.clone(),
    )?;
    subscribe(
        &connection,
        MatchRule::new_signal("org.freedesktop.DBus.Properties", "PropertiesChanged")
            .with_path(PLAYER_PATH),
        tx.clone(),
    )?;
    subscribe(
        &connection,
        MatchRule::new_signal("org.freedesktop.DBus", "NameOwnerChanged"),
        tx,
    )?;

    let _ = ready.send(Ok(()));

    loop {
        connection
            .process(Duration::from_secs(1))
            .context("MPRIS signal dispatch failed")?;
    }
}

fn subscribe(connection: &Connection, rule: MatchRule<'static>, tx: Sender<()>) -> Result<()> {
    let rule_text = rule.match_str();
    connection
        .add_match(rule, move |(): (), _: &Connection, message: &Message| {
            if interesting(message) {
                let _ = tx.send(());
            }
            true
        })
        .with_context(|| format!("cannot subscribe to {rule_text}"))?;
    Ok(())
}

/// `NameOwnerChanged` fires for every service on the bus; only MPRIS names can
/// change the active player. The other match rules are already narrow.
fn interesting(message: &Message) -> bool {
    let is_name_owner = message
        .member()
        .is_some_and(|member| &*member == "NameOwnerChanged");
    if !is_name_owner {
        return true;
    }
    message
        .get1::<String>()
        .is_some_and(|name| name.starts_with(MPRIS_PREFIX))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use dbus::blocking::Connection;
    use dbus::channel::Sender as _;
    use dbus::message::Message;

    use super::{interesting, SignalWatcher, Wake};

    fn name_owner_changed(name: &str) -> Message {
        Message::new_signal(
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "NameOwnerChanged",
        )
        .expect("valid signal")
        .append1(name)
    }

    #[test]
    fn mpris_name_changes_wake_the_loop() {
        assert!(interesting(&name_owner_changed(
            "org.mpris.MediaPlayer2.spotify"
        )));
    }

    #[test]
    fn unrelated_name_changes_are_ignored() {
        assert!(!interesting(&name_owner_changed(
            "org.freedesktop.portal.Desktop"
        )));
    }

    #[test]
    fn player_signals_always_wake_the_loop() {
        let seeked = Message::new_signal(
            "/org/mpris/MediaPlayer2",
            "org.mpris.MediaPlayer2.Player",
            "Seeked",
        )
        .expect("valid signal");
        assert!(interesting(&seeked));
    }

    #[test]
    fn watcher_wakes_on_a_seeked_signal() {
        // The Nix build sandbox and headless CI have no session bus.
        if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
            eprintln!("skipping: no D-Bus session bus");
            return;
        }

        let Ok(watcher) = SignalWatcher::start() else {
            eprintln!("skipping: cannot watch MPRIS signals");
            return;
        };
        let Ok(connection) = Connection::new_session() else {
            eprintln!("skipping: cannot connect to the session bus");
            return;
        };
        let signal = Message::new_signal(
            "/org/mpris/MediaPlayer2",
            "org.mpris.MediaPlayer2.Player",
            "Seeked",
        )
        .expect("valid signal")
        .append1(0i64);
        connection.send(signal).expect("send Seeked");
        assert!(matches!(watcher.wait(Duration::from_secs(2)), Wake::Signal));
    }
}
