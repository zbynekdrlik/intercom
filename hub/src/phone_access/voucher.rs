//! One approval counts at every venue (intercom#115): a listed phone gets a voucher from its hub
//! ([`PhoneAccess::issue_voucher`]), the other venue's hub has it confirmed there
//! ([`PhoneAccess::redeem_voucher`]) and lists the phone itself ([`PhoneAccess::admit`]). The
//! requests are in [`crate::phone_voucher_http`].

use serde::{Deserialize, Serialize};

use super::{
    id_of, is_hex, random_hex, DeviceKey, Inner, Phone, PhoneAccess, Save, CLOCK_SLACK_S,
    MAX_PHONES,
};
use crate::webrtc_signal::{clean_display, PhoneId};

/// How long a voucher for another venue's hub can be redeemed.
pub const VOUCHER_S: i64 = 60;
/// Vouchers open at once, one per phone.
pub const MAX_VOUCHERS: usize = 50;

/// A one-time word for another venue's hub that this phone is approved here.
#[derive(Clone, PartialEq, Eq)]
pub struct Voucher(String);

/// Never the voucher itself in a log.
impl std::fmt::Debug for Voucher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Voucher(..)")
    }
}

impl Voucher {
    pub fn parse(text: &str) -> Option<Self> {
        is_hex(text, 64).then(|| Voucher(text.to_string()))
    }

    /// The text to hand over.
    pub fn code(&self) -> &str {
        &self.0
    }
}

/// What the hub that issued a voucher says about its phone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Vouched {
    /// The phone's id on that hub's list ([`id_of`]).
    pub id: String,
    pub name: String,
}

/// A voucher that was not redeemed yet.
#[derive(Debug)]
pub(super) struct OpenVoucher {
    voucher: Voucher,
    hash: String,
    issued_s: i64,
}

impl OpenVoucher {
    pub(super) fn open(&self, now: i64) -> bool {
        (-CLOCK_SLACK_S..VOUCHER_S).contains(&(now - self.issued_s))
    }
}

/// What is left to do after another hub's approval let a phone in.
#[derive(Debug, Default)]
pub struct Admitted {
    /// The change to write, when there is one.
    pub save: Option<Save>,
    /// The sessions of the phone it took the place of, to end.
    pub end: Vec<PhoneId>,
}

impl Inner {
    /// The phone `hash` when another hub may take its approval from here: valid now and given
    /// here by the cutter, not by the learning days (they take everybody who has the link). An approval that came from another hub is not passed on, or a phone taken off there
    /// would come back through this one.
    fn vouchable(&self, hash: &str, now: i64) -> Option<&Phone> {
        self.stored
            .phones
            .iter()
            .find(|p| p.key_sha256 == hash && p.valid(now) && p.via.is_none() && !p.learned)
    }
}

impl PhoneAccess {
    /// A voucher for another venue's hub, for a phone whose approval here is valid now; it takes
    /// the place of the phone's last one. None in the learning days: they let every phone in, and
    /// that must not open the other venue. A phone they put on the list counts here only.
    pub fn issue_voucher(&self, key: &DeviceKey, now: i64) -> Option<Voucher> {
        let hash = key.hash();
        let mut g = self.lock(now);
        if self.learning_days(&g, now) {
            return None;
        }
        let name = g.vouchable(&hash, now)?.name.clone();
        g.vouchers.retain(|v| v.hash != hash);
        if g.vouchers.len() >= MAX_VOUCHERS {
            tracing::warn!("phone access: too many open vouchers, none given");
            return None;
        }
        let voucher = match random_hex() {
            Ok(code) => Voucher(code),
            Err(e) => {
                tracing::error!(error = %e, "phone access: no random voucher");
                return None;
            }
        };
        tracing::info!(phone = %id_of(&hash), %name, "phone access: a voucher for the other hub");
        g.vouchers.push(OpenVoucher {
            voucher: voucher.clone(),
            hash,
            issued_s: now,
        });
        Some(voucher)
    }

    /// The phone of a voucher, once; `None` = unknown, used, too old, or its approval ended
    /// meanwhile.
    pub fn redeem_voucher(&self, voucher: &Voucher, now: i64) -> Option<Vouched> {
        let mut g = self.lock(now);
        let i = g.vouchers.iter().position(|v| v.voucher == *voucher)?;
        let hash = g.vouchers.remove(i).hash;
        let name = g.vouchable(&hash, now)?.name.clone();
        Some(Vouched {
            id: id_of(&hash),
            name,
        })
    }

    /// Whether this phone should bring a voucher: it is not let in anyway. One the cutter here
    /// turned away too, so that [`Self::admit`] learns who it is at the other hub.
    pub fn may_bring(&self, key: Option<&DeviceKey>, client: &str, now: i64) -> bool {
        let hash = key.map(DeviceKey::hash).unwrap_or_default();
        let g = self.lock(now);
        !g.approved(&hash, now) && !self.learning(&g, &hash, client, now)
    }

    /// The hub at `origin` confirmed this phone's voucher: it goes on the list. One approval there
    /// is one phone here, so an earlier one that came by the same goes off. `Err` = the cutter
    /// answers: he turned the phone away before (its approval at `origin` is then kept out as well,
    /// so a new cookie here does not help it), or the list is full.
    pub fn admit(
        &self,
        key: &DeviceKey,
        origin: &str,
        vouched: &Vouched,
        now: i64,
    ) -> Result<Admitted, Option<Save>> {
        let hash = key.hash();
        if !is_hex(&vouched.id, id_of(&hash).len()) {
            return Err(None);
        }
        let via = format!("{origin} {}", vouched.id);
        let mut g = self.lock(now);
        if g.approved(&hash, now) {
            return Ok(Admitted::default());
        }
        if g.turned_away(&via) {
            return Err(None);
        }
        if g.turned_away(&hash) {
            tracing::info!(phone = %id_of(&hash), origin,
                "phone access: the cutter turned this phone away, its approval at the other hub does not count");
            g.keep_out(via);
            return Err(Some(g.save()));
        }
        let earlier = |p: &Phone| p.via.as_ref() == Some(&via);
        let old = g.stored.phones.iter().position(earlier);
        if old.is_none() && g.stored.phones.len() >= MAX_PHONES {
            return Err(None);
        }
        let end = old
            .map(|i| g.stored.phones.remove(i).key_sha256)
            .filter(|h| *h != hash)
            .and_then(|h| g.sessions.remove(&h))
            .unwrap_or_default();
        g.waiting.retain(|q| q.hash != hash);
        g.queued.retain(|q| q.hash != hash);
        let name = clean_display(&vouched.name);
        tracing::info!(phone = %id_of(&hash), %name, origin,
            "phone access: a phone let in by its approval at the other hub");
        g.approve(hash, name, Some(via), now);
        Ok(Admitted {
            save: Some(g.save()),
            end,
        })
    }
}
