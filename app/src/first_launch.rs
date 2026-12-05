//! At launch, the app has the background agent check whether native
//! notifications may show here, so the window's pages can tell (the bridge's
//! `computer.notifications()`). It never asks the system itself: the page
//! asks only when the person presses Turn on in its own word before the
//! system's prompt, offered while an answer is still working or just after
//! a bot was made (Chat with Work's `notification_offer_controller.js`,
//! bridged in bridge.js), or Allow in Settings > Notifications.
//!
//! The daemon's status starts as `unavailable` and checks permission only
//! when asked to, which starts the notification helper. So the app waits
//! for the agent and sends that quiet check once.

use std::time::{Duration, Instant};

use cww::control::ControlRequest;

use crate::control::Client;
use crate::paths::Paths;

/// How long to wait for the agent to come up.
const PATIENCE: Duration = Duration::from_secs(300);
const POLL: Duration = Duration::from_secs(2);

/// The request sent at launch: a check, never the system's question.
fn launch_request() -> ControlRequest {
    ControlRequest::NotificationPermission { request: false }
}

/// Has the agent check notification permission, on its own thread.
pub fn check_at_launch(paths: Paths) {
    let spawned = std::thread::Builder::new()
        .name("cww-notifications".into())
        .spawn(move || {
            let client = Client::new(paths.socket_path());
            let deadline = Instant::now() + PATIENCE;
            while Instant::now() < deadline {
                match client.request(&launch_request()) {
                    Ok(_) => return,
                    // No agent yet.
                    Err(_) => std::thread::sleep(POLL),
                }
            }
            log::info!("the agent didn't start; notifications weren't checked");
        });
    if let Err(e) = spawned {
        log::warn!("can't check notifications: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_never_asks_the_system() {
        assert!(matches!(
            launch_request(),
            ControlRequest::NotificationPermission { request: false }
        ));
    }
}
