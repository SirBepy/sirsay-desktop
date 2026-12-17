//! The wait before a spoken "press send" presses Enter.
//!
//! Sending is the one spoken command that cannot be undone, so it waits
//! [`SEND_DELAY`] with a visible cancel. Any key press, the overlay's cancel
//! button, or the start of a new recording stops it.

use log::{debug, warn};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

pub const SEND_DELAY: Duration = Duration::from_millis(1_500);
const POLL: Duration = Duration::from_millis(10);

/// Countdowns running now.
static PENDING: AtomicUsize = AtomicUsize::new(0);
/// Every cancel increments it; a countdown that sees it differ from the value
/// it started with has been cancelled.
static CANCEL_EPOCH: AtomicU64 = AtomicU64::new(0);

/// Stops the countdown that is waiting, if any. Returns whether there was one.
pub fn cancel_pending() -> bool {
    if PENDING.load(Ordering::SeqCst) == 0 {
        return false;
    }
    CANCEL_EPOCH.fetch_add(1, Ordering::SeqCst);
    true
}

struct Pending;

impl Pending {
    fn start() -> Self {
        PENDING.fetch_add(1, Ordering::SeqCst);
        Pending
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        PENDING.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Polls `stop` until `total` has passed. True when it ran out with `stop`
/// never firing, which is when the send goes ahead.
fn wait_unless(total: Duration, mut stop: impl FnMut() -> bool, mut sleep: impl FnMut()) -> bool {
    let deadline = Instant::now() + total;
    while Instant::now() < deadline {
        if stop() {
            return false;
        }
        sleep();
    }
    !stop()
}

/// Whether `key` is a keyboard key rather than a mouse button. Mouse buttons
/// can be Handy's own shortcut, and the click that stops a recording must not
/// cancel what that recording said.
fn is_keyboard_key(key: &handy_keys::Key) -> bool {
    use handy_keys::Key;
    !matches!(
        key,
        Key::MouseLeft | Key::MouseRight | Key::MouseMiddle | Key::MouseX1 | Key::MouseX2
    )
}

/// A send that is about to wait. It exists before the overlay shows its cancel
/// button, so a click on that button always finds a countdown to stop, and a
/// key pressed from then on is seen.
pub struct Countdown {
    _pending: Pending,
    epoch: u64,
    listener: Option<handy_keys::KeyboardListener>,
}

/// Registers the countdown. Call it before showing the cancel button.
pub fn begin() -> Countdown {
    let pending = Pending::start();
    let epoch = CANCEL_EPOCH.load(Ordering::SeqCst);
    // Without a listener the overlay button still cancels; say so, because the
    // user was promised that any key does too.
    let listener = handy_keys::KeyboardListener::new()
        .map_err(|e| warn!("Spoken send: cannot watch the keyboard to cancel: {e}"))
        .ok();
    Countdown {
        _pending: pending,
        epoch,
        listener,
    }
}

/// Blocks for [`SEND_DELAY`]. Returns true if Enter should now be pressed, and
/// false if the user cancelled. `superseded` says a newer recording took over.
pub fn wait_to_send(countdown: Countdown, superseded: impl Fn() -> bool) -> bool {
    let Countdown {
        _pending,
        epoch,
        listener,
    } = countdown;
    let mut key_pressed = false;

    let go = wait_unless(
        SEND_DELAY,
        || {
            if let Some(listener) = &listener {
                while let Some(event) = listener.try_recv() {
                    // A modifier alone has no key, and a release is not a press.
                    if event.is_key_down && event.key.as_ref().is_some_and(is_keyboard_key) {
                        key_pressed = true;
                    }
                }
            }
            key_pressed || superseded() || CANCEL_EPOCH.load(Ordering::SeqCst) != epoch
        },
        || std::thread::sleep(POLL),
    );
    debug!("Spoken send: {}", if go { "sending" } else { "cancelled" });
    go
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn the_wait_ends_true_when_nothing_cancels() {
        let started = Instant::now();
        assert!(wait_unless(
            Duration::from_millis(30),
            || false,
            || std::thread::sleep(Duration::from_millis(1))
        ));
        assert!(started.elapsed() >= Duration::from_millis(30));
    }

    #[test]
    fn a_cancel_during_the_wait_stops_it_early() {
        let polls = Cell::new(0);
        let started = Instant::now();
        let go = wait_unless(
            Duration::from_secs(5),
            || {
                polls.set(polls.get() + 1);
                polls.get() >= 3
            },
            || std::thread::sleep(Duration::from_millis(1)),
        );
        assert!(!go);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn a_cancel_that_lands_at_the_deadline_still_wins() {
        // No time to poll in the loop: only the check after it can see this.
        assert!(!wait_unless(Duration::ZERO, || true, || {}));
        assert!(wait_unless(Duration::ZERO, || false, || {}));
    }

    #[test]
    fn cancel_pending_reports_whether_a_countdown_was_waiting() {
        assert!(!cancel_pending());
        let guard = Pending::start();
        let before = CANCEL_EPOCH.load(Ordering::SeqCst);
        assert!(cancel_pending());
        assert!(CANCEL_EPOCH.load(Ordering::SeqCst) > before);
        drop(guard);
        assert!(!cancel_pending());
    }

    #[test]
    fn a_mouse_button_is_not_a_cancelling_key() {
        use std::str::FromStr;
        let key = |name: &str| handy_keys::Key::from_str(name).unwrap();
        assert!(is_keyboard_key(&key("a")));
        assert!(is_keyboard_key(&key("space")));
        assert!(!is_keyboard_key(&handy_keys::Key::MouseLeft));
        assert!(!is_keyboard_key(&key("mouse4")));
    }
}
