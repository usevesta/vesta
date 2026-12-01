//! An invitation this phone was handed (`docs/architecture/invitations.md`,
//! section 1, "The invited person", and section 4, "The phone's side"):
//! from the system (the link opened from a message), from the person ("I
//! have an invitation", pasted) or, in development builds, from the
//! terminal or a file.
//!
//! - **Nothing goes out before "Open".** An invitation that arrives is only
//!   read: it waits in memory, with its secret, until the person opens it.
//!   A link this phone answered before, or whose door is a home of this
//!   phone, is refused before anything is sent.
//! - **"Open"** makes this phone's key for the home (in memory) and asks the
//!   door what the invitation is for; nothing is used up. A home this phone
//!   already has says so instead.
//! - **"Join"** keeps the key in the keystore first (under the door's id),
//!   then answers: the claim is kept in `homes.json` before this phone's
//!   value leaves, and never the secret, which is dropped from memory once
//!   answered. A join that never reached the door lets the key go when the
//!   person leaves it ("Not now"), so the link can be answered later.
//! - **Waiting**: while VESTA is on screen, the phone asks the door where it
//!   stands, one question at a time (the door holds each up to 25 s), and
//!   shows the number to read out. Let in: the home is kept as joining with
//!   the code keeps one (never replacing a home here). Every other ending
//!   forgets the invitation and its key.
//! - Never logged: the link, its secret, the number or anything of the
//!   exchange. Only what kind of thing happened.

use std::sync::{Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use vesta_link::client::invitation::{self, Invitation, InvitationError, Offer, Status};
use vesta_link::homes::HomesError;
use vesta_link::payload::{self, PayloadError, Scanned};
use vesta_link::{EndpointId, SecretKey};

use super::state::{Arrival, InvitationStep, PhoneInvitation};
use super::{Phone, PhoneError, blocking};

/// The page asked for the view this recently: VESTA is on screen, and the
/// phone may ask a door where it stands.
const ON_SCREEN: Duration = Duration::from_secs(60);
/// How long the follower rests when there is nothing to ask, unless woken.
const REST: Duration = Duration::from_secs(2);
/// After a door did not answer: first wait, and the longest.
const RETRY_FIRST: Duration = Duration::from_secs(3);
const RETRY_MAX: Duration = Duration::from_secs(30);
/// At least this long between two questions to doors: a door that answers
/// at once every time (a misbehaving one, or a let-in this phone cannot
/// keep yet) never makes the phone ask in a loop.
const MIN_GAP: Duration = Duration::from_secs(2);
/// At most this many invitations held in memory unanswered (each with its
/// secret): a flood of links from other apps drops the oldest not opened.
const MAX_UNANSWERED: usize = 8;

/// One invitation as this phone holds it.
struct Held {
    door: EndpointId,
    id: String,
    step: InvitationStep,
    /// Until it is answered: the invitation, with its secret, in memory
    /// only.
    invitation: Option<Invitation>,
    /// From "Open": this phone's key for the home, kept in the keystore
    /// only at "Join".
    key: Option<SecretKey>,
    /// From the look: what the door said the invitation is for.
    offer: Option<Offer>,
    /// This run kept `key` in the keystore at "Join" (the door may not have
    /// been reached): looking again is still allowed.
    key_kept: bool,
}

impl Held {
    /// The invitation is over or answered: nothing of its secret stays.
    fn drop_secret(&mut self) {
        self.invitation = None;
        self.key = None;
        self.offer = None;
    }
}

/// The invitations of a [`Phone`].
#[derive(Default)]
pub struct Invitations {
    held: Mutex<Vec<Held>>,
    /// Wakes the follower: a new answer, or the page back on screen.
    wake: tokio::sync::Notify,
    /// When the page last asked for the view.
    page_seen: Mutex<Option<Instant>>,
    /// Tests only: how many times this phone reached out to a door.
    #[cfg(test)]
    pub(super) reached: std::sync::atomic::AtomicUsize,
}

impl Invitations {
    fn held(&self) -> MutexGuard<'_, Vec<Held>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The page asked for the view: VESTA is on screen.
    pub fn page_seen(&self) {
        let was = {
            let mut seen = self
                .page_seen
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            seen.replace(Instant::now())
        };
        if was.is_none_or(|at| at.elapsed() >= ON_SCREEN) {
            self.wake.notify_one();
        }
    }

    fn on_screen(&self) -> bool {
        self.page_seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some_and(|at| at.elapsed() < ON_SCREEN)
    }

    /// What the page shows.
    pub fn views(&self) -> Vec<PhoneInvitation> {
        self.held()
            .iter()
            .map(|held| PhoneInvitation {
                id: held.id.clone(),
                step: held.step.clone(),
            })
            .collect()
    }
}

/// When an invitation ended, as the page shows it.
fn until(at: vesta_core::Timestamp) -> String {
    at.to_string()
}

impl Phone {
    /// A link from the system or the person: an invitation arrives
    /// (nothing is sent), or what else it is.
    pub fn arrive(&self, link: &str) -> Arrival {
        let link = link.trim();
        if !payload::is_invitation(link) {
            return match payload::read_link(link) {
                Ok(Scanned::Code(_)) => Arrival::Code,
                Err(PayloadError::UnknownVersion) => Arrival::Outdated,
                _ => Arrival::NotVesta,
            };
        }
        let invitation = match Invitation::read(link) {
            Ok(invitation) => invitation,
            Err(PayloadError::UnknownVersion) => return Arrival::Outdated,
            Err(_) => return Arrival::Damaged,
        };
        let door = invitation.door();
        let id = self.handles.of(&door);
        self.sync_claims();
        let homes = self.proxy.homes();
        {
            let mut held = self.invitations.held();
            // Opened again from the message: the one already here.
            if held.iter().any(|held| held.door == door) {
                return Arrival::Arrived { id };
            }
            let (step, invitation) = if homes.get(&door).is_some() {
                // A door that is the key of a home here: never answered.
                (InvitationStep::Broken, None)
            } else if homes.opened_before(&door) {
                (InvitationStep::Spent, None)
            } else if vesta_core::Timestamp::now() >= invitation.ends_at() {
                (
                    InvitationStep::Ended {
                        until: until(invitation.ends_at()),
                    },
                    None,
                )
            } else {
                (InvitationStep::Arrived, Some(invitation))
            };
            // Bounded: the oldest one never opened makes room.
            let unanswered = held.iter().filter(|held| held.invitation.is_some()).count();
            let oldest = held
                .iter()
                .position(|held| matches!(held.step, InvitationStep::Arrived));
            if let Some(at) =
                oldest.filter(|_| invitation.is_some() && unanswered >= MAX_UNANSWERED)
            {
                held.remove(at);
            }
            held.push(Held {
                door,
                id: id.clone(),
                step,
                invitation,
                key: None,
                offer: None,
                key_kept: false,
            });
        }
        tracing::info!("an invitation arrived");
        self.refresh();
        Arrival::Arrived { id }
    }

    /// About to reach out to a door: the only three places this phone does
    /// (look, answer, status). Counted in tests.
    fn reaching_out(&self) {
        #[cfg(test)]
        self.invitations
            .reached
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// The answers kept in `homes.json` (from an earlier run, say) are
    /// shown as waiting.
    fn sync_claims(&self) {
        let claims = self.proxy.homes().claims();
        let mut held = self.invitations.held();
        for claim in claims {
            let door = claim.door();
            if held.iter().any(|held| held.door == door) {
                continue;
            }
            held.push(Held {
                door,
                id: self.handles.of(&door),
                step: InvitationStep::Waiting {
                    home: claim.home_name().to_owned(),
                    number: None,
                    unreachable: false,
                },
                invitation: None,
                key: None,
                offer: None,
                key_kept: false,
            });
        }
    }

    /// Changes the step of the invitation `door`, if it is still held.
    fn set_step(&self, door: &EndpointId, change: impl FnOnce(&mut Held)) {
        {
            let mut held = self.invitations.held();
            if let Some(held) = held.iter_mut().find(|held| held.door == *door) {
                change(held);
            }
        }
        self.refresh();
    }

    /// "Open": asks the door what the invitation is for, with this phone's
    /// new key for the home. Uses nothing up. Again after it could not
    /// reach the home.
    pub async fn open_invitation(&self, id: &str) -> Result<(), PhoneError> {
        let homes = self.proxy.homes().clone();
        let looking = {
            let mut held = self.invitations.held();
            let held = held
                .iter_mut()
                .find(|held| held.id == id)
                .ok_or(PhoneError::NotFound)?;
            // Again after the home could not be reached, before or after
            // "Join": looking uses nothing up, and a key kept at "Join" is
            // the same key.
            let can = matches!(
                held.step,
                InvitationStep::Arrived | InvitationStep::Unreachable
            );
            let Some(invitation) = held.invitation.clone().filter(|_| can) else {
                return Err(PhoneError::Failed);
            };
            // Asked again: what changed since it arrived (a home added with
            // that key, the link answered from elsewhere in this app).
            let refused = if homes.get(&held.door).is_some() {
                Some(InvitationStep::Broken)
            } else if homes.opened_before(&held.door) && !held.key_kept {
                Some(InvitationStep::Spent)
            } else {
                None
            };
            if let Some(step) = refused {
                held.step = step;
                held.drop_secret();
                None
            } else {
                let key = match held.key.clone() {
                    Some(key) => key,
                    None => invitation::new_key().map_err(|_| PhoneError::Failed)?,
                };
                held.key = Some(key.clone());
                held.step = InvitationStep::Looking;
                Some((held.door, invitation, key))
            }
        };
        self.refresh();
        let Some((door, invitation, key)) = looking else {
            return Ok(());
        };
        self.reaching_out();
        let looked = invitation::look(&invitation, &key, &self.settings.client).await;
        drop(invitation);
        let homes = self.proxy.homes().list();
        self.set_step(&door, |held| match looked {
            Ok(offer) => {
                if let Some(here) = homes
                    .iter()
                    .find(|entry| offer.is_home(&entry.home.home_id))
                {
                    held.step = InvitationStep::AlreadyHere {
                        home: here.display_name().to_owned(),
                    };
                    held.drop_secret();
                } else {
                    held.step = InvitationStep::Offer {
                        home: offer.home_name.clone(),
                        role: offer.role,
                        guest_until: offer.guest_until.map(until),
                    };
                    held.offer = Some(offer);
                }
            }
            Err(error) => {
                tracing::info!("looking at an invitation did not work: {error}");
                held.step = ending(&error, held.invitation.as_ref());
                if !matches!(held.step, InvitationStep::Unreachable) {
                    held.drop_secret();
                }
            }
        });
        Ok(())
    }

    /// "Join": keeps this phone's key, then answers the invitation. Again
    /// after it could not reach the home or keep the answer.
    pub async fn join_invitation(&self, id: &str) -> Result<(), PhoneError> {
        let (door, invitation, key, offer) = {
            let mut held = self.invitations.held();
            let held = held
                .iter_mut()
                .find(|held| held.id == id)
                .ok_or(PhoneError::NotFound)?;
            let can = matches!(
                held.step,
                InvitationStep::Offer { .. }
                    | InvitationStep::Unreachable
                    | InvitationStep::NotKept
            );
            let (Some(invitation), Some(key), Some(offer)) = (
                held.invitation.clone(),
                held.key.clone(),
                held.offer.clone(),
            ) else {
                return Err(PhoneError::Failed);
            };
            if !can {
                return Err(PhoneError::Failed);
            }
            held.step = InvitationStep::Joining;
            (held.door, invitation, key, offer)
        };
        self.refresh();

        // The key first: a keystore that refuses leaves nothing anywhere.
        match self.keep_key(door, key.clone()).await {
            Ok(()) => self.set_step(&door, |held| held.key_kept = true),
            Err(step) => {
                self.set_step(&door, |held| {
                    held.step = step;
                    if !matches!(held.step, InvitationStep::NotKept) {
                        held.drop_secret();
                    }
                });
                return Ok(());
            }
        }
        let homes = self.proxy.homes().clone();
        self.reaching_out();
        let claimed = invitation::claim(
            &invitation,
            &offer,
            &key,
            &self.settings.client,
            // Kept before this phone's value leaves: it is never sent twice.
            |claim| homes.keep_claim(claim).is_ok(),
        )
        .await;
        drop(invitation);
        match claimed {
            Ok(claimed) => {
                tracing::info!("answered an invitation; waiting to be let in");
                self.set_step(&door, |held| {
                    held.step = InvitationStep::Waiting {
                        home: claimed.claim.home_name().to_owned(),
                        number: claimed.number.map(|number| number.to_string()),
                        unreachable: false,
                    };
                    held.drop_secret();
                });
                self.invitations.wake.notify_one();
            }
            Err(error @ (InvitationError::Unreachable | InvitationError::NotKept)) => {
                // Nothing reached the door: the key stays for another try.
                tracing::info!("answering an invitation did not work: {error}");
                self.set_step(&door, |held| {
                    held.step = if matches!(error, InvitationError::NotKept) {
                        InvitationStep::NotKept
                    } else {
                        InvitationStep::Unreachable
                    };
                });
            }
            Err(error) => {
                tracing::info!("answering an invitation did not work: {error}");
                let ends_at = offer.ends_at;
                self.forget(door).await;
                self.set_step(&door, |held| {
                    held.step = match error {
                        InvitationError::Ended => InvitationStep::Ended {
                            until: until(ends_at),
                        },
                        InvitationError::Used => InvitationStep::Used,
                        _ => InvitationStep::Broken,
                    };
                    held.drop_secret();
                });
            }
        }
        Ok(())
    }

    /// Keeps this phone's key for the home behind the invitation of
    /// `door`, or finds the one kept at an earlier try that never reached
    /// the door. The step to show when it cannot.
    async fn keep_key(&self, door: EndpointId, key: SecretKey) -> Result<(), InvitationStep> {
        let homes = self.proxy.homes().clone();
        let kept = blocking(move || {
            match homes.keep_invitation_key(&door, &key) {
                Err(HomesError::AlreadyOpened) => {}
                other => return other,
            }
            // Kept at an earlier "Join" that never reached the door: the same
            // key, and no answer kept for it.
            let earlier = homes.invitation_key(&door)?;
            let answered = homes.claims().iter().any(|claim| claim.door() == door);
            if answered || earlier.public() != key.public() {
                return Err(HomesError::AlreadyOpened);
            }
            Ok(())
        })
        .await;
        match kept {
            Ok(()) => Ok(()),
            Err(HomesError::AlreadyHere) => Err(InvitationStep::Broken),
            Err(HomesError::AlreadyOpened) => Err(InvitationStep::Spent),
            Err(error) => {
                tracing::warn!("could not keep this phone's key for an invitation: {error}");
                Err(InvitationStep::NotKept)
            }
        }
    }

    /// Forgets the invitation of `door` and this phone's key for it: never
    /// answered again from this phone.
    async fn forget(&self, door: EndpointId) {
        let homes = self.proxy.homes().clone();
        if let Err(error) = blocking(move || homes.forget_invitation(&door)).await {
            tracing::warn!("could not forget an invitation: {error}");
        }
    }

    /// "Not now", or the page showed how it ended. A waiting answer, or
    /// one under way, is not dismissed: the phone keeps waiting.
    pub async fn dismiss_invitation(&self, id: &str) -> Result<(), PhoneError> {
        let removed = {
            let mut held = self.invitations.held();
            let at = held
                .iter()
                .position(|held| held.id == id)
                .ok_or(PhoneError::NotFound)?;
            if matches!(
                held[at].step,
                InvitationStep::Looking | InvitationStep::Joining | InvitationStep::Waiting { .. }
            ) {
                return Err(PhoneError::Failed);
            }
            held.remove(at)
        };
        // A key kept at "Join" whose door was never reached is let go: "Not
        // now" keeps nothing, and the link can be answered later.
        if matches!(
            removed.step,
            InvitationStep::Unreachable | InvitationStep::NotKept
        ) && removed.offer.is_some()
        {
            let homes = self.proxy.homes().clone();
            let door = removed.door;
            match blocking(move || homes.drop_unanswered(&door)).await {
                Ok(()) | Err(HomesError::AlreadyOpened) => {}
                Err(error) => tracing::warn!("could not let go of an invitation's key: {error}"),
            }
        }
        drop(removed);
        self.refresh();
        Ok(())
    }

    /// The door of an answer waiting to be let in, other than `after` when
    /// there are several (one at a time, in turn).
    fn next_waiting(&self, after: Option<EndpointId>) -> Option<EndpointId> {
        let held = self.invitations.held();
        let waiting: Vec<EndpointId> = held
            .iter()
            .filter(|held| matches!(held.step, InvitationStep::Waiting { .. }))
            .map(|held| held.door)
            .collect();
        let start = after
            .and_then(|after| waiting.iter().position(|door| *door == after))
            .map_or(0, |at| at + 1);
        waiting.get(start).or_else(|| waiting.first()).copied()
    }

    /// Asks the door of `door` where this phone stands, once (the door
    /// holds the question up to 25 s). `false` when the home was not
    /// reached.
    async fn ask_door(&self, door: EndpointId) -> bool {
        let Some(claim) = self
            .proxy
            .homes()
            .claims()
            .into_iter()
            .find(|claim| claim.door() == door)
        else {
            // Forgotten meanwhile (another ending).
            return true;
        };
        let homes = self.proxy.homes().clone();
        let key = match blocking(move || homes.invitation_key(&door)).await {
            Ok(key) => key,
            Err(error) => {
                tracing::warn!("this phone's key for an invitation is gone: {error}");
                self.forget(door).await;
                self.set_step(&door, |held| held.step = InvitationStep::NotKept);
                return true;
            }
        };
        let home = claim.home_name().to_owned();
        self.reaching_out();
        let status = invitation::status(&claim, &key, &self.settings.client).await;
        drop(key);
        match status {
            Ok(Status::Waiting(number)) => {
                self.set_step(&door, |held| {
                    held.step = InvitationStep::Waiting {
                        home,
                        number: Some(number.to_string()),
                        unreachable: false,
                    };
                });
                true
            }
            Ok(Status::LetIn(joined)) => {
                // This phone's own name for a home it already has, never
                // the one the door gives.
                let here = self
                    .proxy
                    .homes()
                    .list()
                    .into_iter()
                    .find(|entry| {
                        entry.home.hub == joined.home.hub
                            || entry.home.home_id == joined.home.home_id
                    })
                    .map(|entry| entry.display_name().to_owned());
                let homes = self.proxy.homes().clone();
                match blocking(move || homes.add_invited(*joined, &door)).await {
                    Ok(entry) => {
                        tracing::info!("let in by the home that sent an invitation");
                        let step = InvitationStep::LetIn {
                            home: self.handles.of(&entry.home.hub),
                            name: entry.display_name().to_owned(),
                        };
                        self.set_step(&door, |held| held.step = step);
                        true
                    }
                    Err(HomesError::AlreadyHere) => {
                        self.forget(door).await;
                        // A home here: said so. Anything else (a name an
                        // invitation or the keystore holds): a door that
                        // does not add up.
                        let step = match here {
                            Some(home) => InvitationStep::AlreadyHere { home },
                            None => InvitationStep::Broken,
                        };
                        self.set_step(&door, |held| held.step = step);
                        true
                    }
                    Err(error) => {
                        // The door gives it again until this phone connects:
                        // asked again later, not at once.
                        tracing::warn!("let in, but the home could not be kept yet: {error}");
                        false
                    }
                }
            }
            Ok(Status::NotLetIn) => {
                self.forget(door).await;
                self.set_step(&door, |held| {
                    held.step = InvitationStep::NotLetIn { home };
                });
                true
            }
            Ok(Status::Ended) | Err(InvitationError::Ended) => {
                let ended = claim.waits_until();
                self.forget(door).await;
                self.set_step(&door, |held| {
                    held.step = InvitationStep::Ended {
                        until: until(ended),
                    };
                });
                true
            }
            Err(InvitationError::Unreachable) => {
                self.set_step(&door, |held| {
                    if let InvitationStep::Waiting { unreachable, .. } = &mut held.step {
                        *unreachable = true;
                    }
                });
                false
            }
            Err(error) => {
                tracing::info!("an invitation stopped working: {error}");
                self.forget(door).await;
                self.set_step(&door, |held| held.step = InvitationStep::Broken);
                true
            }
        }
    }
}

/// How a look or an answer that did not work ends, in the page's words.
fn ending(error: &InvitationError, invitation: Option<&Invitation>) -> InvitationStep {
    match error {
        InvitationError::Ended => InvitationStep::Ended {
            until: invitation
                .map(|invitation| until(invitation.ends_at()))
                .unwrap_or_default(),
        },
        InvitationError::Used => InvitationStep::Used,
        InvitationError::Unreachable => InvitationStep::Unreachable,
        InvitationError::NotKept => InvitationStep::NotKept,
        InvitationError::Broken | InvitationError::Random(_) => InvitationStep::Broken,
    }
}

/// Asks the doors of the answers waiting to be let in, while the phone
/// lives and VESTA is on screen, one question at a time.
pub async fn follow(phone: Weak<Phone>) {
    let mut last = None;
    let mut wait = RETRY_FIRST;
    let mut asked: Option<tokio::time::Instant> = None;
    loop {
        let Some(strong) = phone.upgrade() else {
            return;
        };
        strong.sync_claims();
        let next = strong
            .invitations
            .on_screen()
            .then(|| strong.next_waiting(last))
            .flatten();
        let Some(door) = next else {
            // Held for the rest at most: the phone goes once it is let go.
            let _ = tokio::time::timeout(REST, strong.invitations.wake.notified()).await;
            continue;
        };
        last = Some(door);
        if let Some(asked) = asked {
            tokio::time::sleep_until(asked + MIN_GAP).await;
        }
        asked = Some(tokio::time::Instant::now());
        if strong.ask_door(door).await {
            wait = RETRY_FIRST;
        } else {
            drop(strong);
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(RETRY_MAX);
        }
    }
}
