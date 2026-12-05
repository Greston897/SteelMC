//! Merchant menu (the villager and wandering trader trade screen).
//!
//! Vanilla `MerchantMenu` shows two payment slots and a result slot above the
//! player inventory. The offers themselves travel in a separate `merchant_offers`
//! packet, which is why the menu cannot be built from the slot layout alone.
//!
//! Steel differs from vanilla in one place: vanilla keeps the trade list on the
//! menu and syncs the payment from the slots every tick, while here the trades
//! come out of the villager and the menu mirrors them. The visible behaviour is
//! the same — pay, take the result, the stock drops.
//!
//! Slot layout, matching `merchant` (39 slots):
//! - Slots 0 and 1: the two payment slots
//! - Slot 2: the result, take-only
//! - Slots 3-38: the player inventory

use std::sync::Arc;

use steel_protocol::packets::game::{CMerchantOffers, MerchantOffer};
use steel_registry::item_stack::ItemStack;
use steel_registry::{vanilla_criteria_triggers, vanilla_custom_stats, vanilla_menu_types};
use steel_utils::locks::SyncMutex;

use crate::entity::villager_gossip::{GossipStore, GossipType};
use crate::entity::villager_trades::TradeOffer;
use crate::inventory::click::{Click, ClickOutcome};
use crate::inventory::lock::ContainerLockGuard;
use crate::inventory::menu::MenuKind;
use crate::inventory::menu::behavior::MenuBehavior;
use crate::inventory::prelude::*;
use crate::player::Player;
use crate::player::advancement::predicate::TriggerContext;
use crate::player::player_inventory::PlayerInventory;

/// Index of the first payment slot.
const COST_SLOT_A: usize = 0;
/// Index of the second payment slot.
const COST_SLOT_B: usize = 1;
/// Index of the result slot.
const RESULT_SLOT: usize = 2;
/// Vanilla `MerchantOffer.priceMultiplier` for the built-in trade table.
const PRICE_MULTIPLIER: f32 = 0.05;
/// Vanilla files two points of Trading gossip per completed trade.
const TRADE_GOSSIP: i32 = 2;
/// Number of trade-specific slots, i.e. where the player inventory starts.
const TRADE_SLOTS: usize = 3;

/// Shared handle to a villager's trade list.
pub type SharedTrades = Arc<SyncMutex<Vec<TradeOffer>>>;

/// Callback a merchant menu runs when it closes, carrying the player that had
/// it open.
type OnClose = Box<dyn FnOnce(&Player) + Send>;

/// Merchant menu state.
pub struct MerchantKind {
    /// The villager's offers, shared with the entity so a completed trade
    /// updates the stock the next time the screen opens.
    trades: SharedTrades,
    /// Container backing the two payment slots and the result.
    trade_container: ContainerRef,
    /// Called when the screen closes, carrying the player that had it open.
    ///
    /// Vanilla `AbstractVillager.stopTrading` runs from the menu's `removed`
    /// hook; Steel uses this callback so the entity can clear its trading
    /// player without the menu knowing about entities.
    ///
    /// Behind a mutex because [`MenuKind`] requires `Sync` and a boxed
    /// `FnOnce` is not: the callback is moved out through the mutex, which is
    /// the same access pattern as the plain `take` it replaces.
    on_close: SyncMutex<Option<OnClose>>,
    /// The villager's gossip, used to apply the reputation discount on open.
    /// A wandering trader has no gossip store and passes `None`.
    gossip: Option<Arc<SyncMutex<GossipStore>>>,
    /// The reputation discount currently folded into every offer, so it can be
    /// replaced or removed exactly once.
    customer_discount: i32,
}

// SAFETY: This Steel-owned key uniquely identifies the concrete menu kind
// within the process.
unsafe impl steel_utils::DowncastType for MerchantKind {
    const TYPE_KEY: steel_utils::DowncastTypeKey =
        steel_utils::DowncastTypeKey::new("steel:menu/merchant");
}

impl MerchantKind {
    /// Creates the kind over a shared trade list.
    #[must_use]
    pub const fn new(trades: SharedTrades, trade_container: ContainerRef) -> Self {
        Self {
            trades,
            trade_container,
            on_close: SyncMutex::new(None),
            gossip: None,
            customer_discount: 0,
        }
    }

    /// Shares the villager's gossip with the menu so `update_special_prices`
    /// can lower the prices for the customer who is browsing.
    #[must_use]
    pub fn with_gossip(mut self, gossip: Arc<SyncMutex<GossipStore>>) -> Self {
        self.gossip = Some(gossip);
        self
    }

    /// Vanilla `Villager.updateSpecialPrices`: the customer's reputation lowers
    /// the first payment of every offer.
    ///
    /// Vanilla applies the discount when the offers are sent and clears it when
    /// the screen closes (`stopTrading`). The applied delta is remembered so a
    /// reopen or a close can replace it instead of stacking it.
    pub fn update_special_prices(&mut self, player: &Player, price_multiplier: f32) {
        let discount = self
            .gossip
            .as_ref()
            .map_or(0, |gossip| {
                crate::entity::villager_gossip::reputation_discount(
                    gossip.lock().reputation(player.uuid()),
                    price_multiplier,
                )
            });
        self.apply_price_delta(discount);
    }

    /// The first-payment counts the current offers would ask for, in offer
    /// order. The tests use it to observe the applied price delta.
    #[cfg(test)]
    fn apply_discount_counts(&self) -> Vec<i32> {
        self.trades
            .lock()
            .iter()
            .map(TradeOffer::adjusted_cost_a)
            .map(|cost| cost.count())
            .collect()
    }

    /// Removes every reputation discount, as vanilla `stopTrading` does.
    pub fn reset_special_prices(&mut self) {
        self.apply_price_delta(0);
    }

    /// Folds `discount` into every offer, replacing the one applied before.
    pub(crate) fn apply_price_delta(&mut self, discount: i32) {
        let previous = self.customer_discount;
        if previous == discount {
            return;
        }
        self.customer_discount = discount;
        let change = discount.saturating_sub(previous);
        if change == 0 {
            return;
        }
        let mut trades = self.trades.lock();
        for offer in trades.iter_mut() {
            offer.add_to_special_price_diff(change);
        }
    }

    /// Registers a callback that runs when the trade screen closes.
    #[must_use]
    pub fn with_on_close(self, on_close: impl FnOnce(&Player) + Send + 'static) -> Self {
        self.set_on_close(on_close);
        self
    }

    /// Stores the close callback without consuming the kind.
    ///
    /// [`Menu`] boxes its kind, so the callback has to be installable through a
    /// mutable borrow after the menu was built.
    pub fn set_on_close(&self, on_close: impl FnOnce(&Player) + Send + 'static) {
        *self.on_close.lock() = Some(Box::new(on_close));
    }

    /// The offers currently on sale.
    #[must_use]
    pub fn offers(&self) -> Vec<TradeOffer> {
        self.trades.lock().clone()
    }

    /// The offer the current payment slots pay for, if any.
    ///
    /// Vanilla picks the offer by matching the payment against every trade; the
    /// first match wins, which matters when a villager sells two trades with the
    /// same cost.
    fn matching_offer(&self, paid_a: &ItemStack, paid_b: &ItemStack) -> Option<usize> {
        let trades = self.trades.lock();
        trades.iter().position(|offer| {
            !offer.is_out_of_stock()
                && matches_payment(&offer.base_cost_a, paid_a)
                && (offer.base_cost_b.is_empty() || matches_payment(&offer.base_cost_b, paid_b))
        })
    }
}

/// Converts a trade into the wire form the client renders.
fn offer_to_packet(offer: &TradeOffer) -> MerchantOffer {
    MerchantOffer {
        base_cost_a: offer.base_cost_a.clone(),
        result: offer.result.clone(),
        cost_b: offer.base_cost_b.clone(),
        out_of_stock: offer.is_out_of_stock(),
        uses: offer.uses,
        max_uses: offer.max_uses,
        xp: offer.xp,
        special_price_diff: offer.special_price_diff,
        price_multiplier: PRICE_MULTIPLIER,
        demand: offer.demand,
    }
}

/// Whether a payment slot holds enough of the item an offer asks for.
fn matches_payment(cost: &ItemStack, paid: &ItemStack) -> bool {
    !paid.is_empty() && ItemStack::is_same_item(cost, paid) && paid.count() >= cost.count()
}

/// Builds the merchant menu over a villager's trade list.
///
/// `closing` receives the villager's entity id so the menu can refuse to reopen
/// after the villager dies or walks away; callers that do not track that pass
/// `None`.
#[must_use]
pub fn merchant(
    inventory: Shared<PlayerInventory>,
    container_id: u8,
    trades: SharedTrades,
) -> Menu {
    let trade_container: ContainerRef = SimpleContainer::new(TRADE_SLOTS).into_shared().into();

    let mut builder = MenuBuilder::new(&vanilla_menu_types::MERCHANT, container_id);
    let trade = builder.section(&trade_container, TRADE_SLOTS);
    let player = builder.player_inventory(&inventory);

    builder.route(trade, player.all(), FillDirection::Backward);
    builder.route(player.all(), trade, FillDirection::Forward);

    builder.build(MerchantKind::new(trades, trade_container))
}

/// Builds the merchant menu over a villager's trade list and gossip store, so
/// the customer's reputation lowers the prices they see.
#[must_use]
pub fn merchant_with_gossip(
    inventory: Shared<PlayerInventory>,
    container_id: u8,
    trades: SharedTrades,
    gossip: Arc<SyncMutex<GossipStore>>,
) -> Menu {
    let trade_container: ContainerRef = SimpleContainer::new(TRADE_SLOTS).into_shared().into();

    let mut builder = MenuBuilder::new(&vanilla_menu_types::MERCHANT, container_id);
    let trade = builder.section(&trade_container, TRADE_SLOTS);
    let player = builder.player_inventory(&inventory);

    builder.route(trade, player.all(), FillDirection::Backward);
    builder.route(player.all(), trade, FillDirection::Forward);

    builder.build(MerchantKind::new(trades, trade_container).with_gossip(gossip))
}

impl MenuKind for MerchantKind {
    fn removed(&mut self, _behavior: &mut MenuBehavior, player: &Player) {
        // Vanilla `AbstractVillager.stopTrading` drops the customer's prices.
        self.reset_special_prices();
        let on_close = self.on_close.lock().take();
        if let Some(on_close) = on_close {
            on_close(player);
        }
    }

    /// Vanilla `MerchantMenu.setSelectionHint`: the selected index only decides
    /// which offer the result slot mirrors. Steel matches the offer from the
    /// payment slots instead, so a selection is accepted but has no lasting
    /// effect — the screen still shows the offer the payment pays for.
    fn select_trade(&mut self, _behavior: &mut MenuBehavior, index: i32, _player: &Player) -> bool {
        let count = self.trades.lock().len();
        let Ok(index) = usize::try_from(index) else {
            return false;
        };
        index < count
    }

    fn on_open(
        &mut self,
        behavior: &mut MenuBehavior,
        _guard: &mut ContainerLockGuard,
        player: &Player,
    ) {
        // Vanilla `Villager.startTrading` runs `updateSpecialPrices` before the
        // offers travel, so the customer sees the reputation-adjusted price.
        self.update_special_prices(player, PRICE_MULTIPLIER);
        // Vanilla sends the offers right after the screen packet, before the
        // slot contents: the client needs them to draw the trade list and to
        // work out which recipe the payment slots match.
        let offers = self.offers();
        let villager_level = 1;
        let villager_xp: i32 = offers
            .iter()
            .map(|o| o.uses.saturating_mul(o.xp.max(0)))
            .fold(0_i32, i32::saturating_add);
        player.send_packet(CMerchantOffers {
            container_id: i32::from(behavior.container_id()),
            offers: offers.iter().map(offer_to_packet).collect(),
            villager_level,
            villager_xp,
            show_progress: villager_level > 0,
            can_restock: true,
        });
    }

    fn on_tick(
        &mut self,
        _behavior: &mut MenuBehavior,
        guard: &mut ContainerLockGuard,
        _player: &Player,
    ) {
        // Vanilla recomputes the result slot from the payment before syncing.
        // Without this the client would show whatever the server last wrote,
        // which goes stale as soon as the player pays with a different item.
        let container_id = self.trade_container.container_id();
        let Some(container) = guard.get(container_id) else {
            return;
        };
        let paid_a = container.get_item(COST_SLOT_A);
        let paid_b = container.get_item(COST_SLOT_B);

        let result = if paid_a.is_empty() {
            ItemStack::empty()
        } else {
            self.matching_offer(paid_a, paid_b)
                .and_then(|index| {
                    self.trades
                        .lock()
                        .get(index)
                        .map(|offer| offer.result.clone())
                })
                .unwrap_or_else(ItemStack::empty)
        };

        let current = container.get_item(RESULT_SLOT);
        if !ItemStack::is_same_item_same_components(current, &result)
            || current.count() != result.count()
        {
            let _ = guard.set_item(container_id, RESULT_SLOT, result);
        }
    }

    fn on_slot_clicked(
        &mut self,
        _behavior: &mut MenuBehavior,
        guard: &mut ContainerLockGuard,
        click: Click,
        player: &Player,
    ) -> ClickOutcome {
        let Some(slot) = click.slot() else {
            return ClickOutcome::Fallthrough;
        };
        if slot != RESULT_SLOT {
            return ClickOutcome::Fallthrough;
        }

        // Vanilla `MerchantResultSlot.onTake`: taking the result spends the
        // payment and one use of the selected offer. Only a pickup or a
        // shift-click pays; throwing or swapping the result does not.
        let (Click::Pickup { .. } | Click::QuickMove { .. }) = click else {
            return ClickOutcome::Consume;
        };

        let container_id = self.trade_container.container_id();
        let Some(container) = guard.get(container_id) else {
            return ClickOutcome::Consume;
        };
        let paid_a = container.get_item(COST_SLOT_A);
        let paid_b = container.get_item(COST_SLOT_B);
        if paid_a.is_empty() {
            return ClickOutcome::Consume;
        }

        let Some(index) = self.matching_offer(paid_a, paid_b) else {
            return ClickOutcome::Consume;
        };

        // The trade is only paid for when the player can hold the result.
        let mut trades = self.trades.lock();
        let Some(offer) = trades.get_mut(index) else {
            return ClickOutcome::Consume;
        };
        let result = offer.result.clone();
        let cost_a = offer.adjusted_cost_a();
        let cost_b = offer.base_cost_b.clone();

        let inv_id = ContainerId::from_arc(&player.inventory);
        let Some(inventory) = guard.get_typed_mut::<PlayerInventory>(inv_id) else {
            return ClickOutcome::Consume;
        };
        let leftover = inventory.add_or_return(result.clone());
        if !leftover.is_empty() {
            return ClickOutcome::Consume;
        }

        offer.record_use();
        drop(trades);
        // Vanilla `MerchantResultSlot` files two points of Trading gossip per
        // completed trade, which is what earns the reputation discount back.
        if let Some(gossip) = self.gossip.as_ref() {
            gossip
                .lock()
                .add(player.uuid(), GossipType::Trading, TRADE_GOSSIP);
        }

        let _ = guard.remove_item(container_id, COST_SLOT_A, cost_a.count());
        if !cost_b.is_empty() {
            let _ = guard.remove_item(container_id, COST_SLOT_B, cost_b.count());
        }

        // Vanilla `MerchantResultSlot.onTake` awards `Stats.TRADED_WITH_VILLAGER`
        // and fires `CriteriaTriggers.TRADE_WITH_VILLAGER` (`villager_trade`),
        // which `minecraft:adventure/trade` listens for.
        guard.run_unlocked(|| {
            player.award_custom_stat(&vanilla_custom_stats::TRADED_WITH_VILLAGER);
            player.trigger_advancement_with_context(
                &vanilla_criteria_triggers::VILLAGER_TRADE,
                &TriggerContext::item(&result.item().key).with_item_stack(&result),
            );
        });
        ClickOutcome::Consume
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::villager_trades::offers_for;
    use steel_registry::vanilla_items::STICK;
    use steel_registry::vanilla_items::WHEAT;

    #[test]
    fn the_merchant_menu_has_three_trade_slots_above_the_inventory() {
        assert_eq!(vanilla_menu_types::MERCHANT.slot_count, 39);
        assert_eq!(TRADE_SLOTS + 27 + 9, 39);
    }

    #[test]
    fn an_empty_trade_list_still_builds_a_menu() {
        let inventory = PlayerInventory::new().into_shared();
        let trades = Arc::new(SyncMutex::new(Vec::new()));
        let menu = merchant(inventory, 0, trades);
        assert_eq!(menu.behavior().slot_count(), 39);
    }

    #[test]
    fn a_payment_must_cover_the_whole_cost() {
        use steel_registry::vanilla_items;
        let cost = ItemStack::with_count(&vanilla_items::EMERALD, 5);
        let exact = ItemStack::with_count(&vanilla_items::EMERALD, 5);
        let short = ItemStack::with_count(&vanilla_items::EMERALD, 4);
        let other = ItemStack::with_count(&vanilla_items::WHEAT, 5);

        assert!(matches_payment(&cost, &exact));
        assert!(!matches_payment(&cost, &short));
        assert!(!matches_payment(&cost, &other));
        assert!(!matches_payment(&cost, &ItemStack::empty()));
    }

    #[test]
    fn a_reputation_discount_lowers_the_price_once_and_is_reversible() {
        let trades = Arc::new(SyncMutex::new(offers_for("minecraft:farmer")));
        let base: Vec<i32> = trades
            .lock()
            .iter()
            .map(TradeOffer::adjusted_cost_a)
            .map(|cost| cost.count())
            .collect();
        let container: ContainerRef = SimpleContainer::new(TRADE_SLOTS).into_shared().into();
        let mut kind = MerchantKind::new(Arc::clone(&trades), container);

        // Reputation 100 at the vanilla 0.05 multiplier is a five-item discount.
        kind.apply_price_delta(-5);
        assert_eq!(kind.apply_discount_counts(), discounted(&base, -5));

        // Re-applying the same delta must not stack.
        kind.apply_price_delta(-5);
        assert_eq!(kind.apply_discount_counts(), discounted(&base, -5));

        // Closing the screen restores the untouched prices.
        kind.apply_price_delta(0);
        assert_eq!(kind.apply_discount_counts(), base);
    }

    /// The first-payment counts a menu would offer, for the price tests.
    fn discounted(base: &[i32], percent: i32) -> Vec<i32> {
        base.iter()
            .map(|count| (count + count * percent / 100).max(1))
            .collect()
    }

    #[test]
    fn an_offer_without_a_second_cost_ignores_the_second_slot() {
        let trades = Arc::new(SyncMutex::new(offers_for("minecraft:farmer")));
        let container: ContainerRef = SimpleContainer::new(TRADE_SLOTS).into_shared().into();
        let kind = MerchantKind::new(trades, container);

        let wheat = ItemStack::with_count(&WHEAT, 20);
        // The first farmer trade is 20 wheat for an emerald and takes no second
        // payment, so a filled second slot must not block it.
        let bogus_second = ItemStack::with_count(&STICK, 1);
        assert_eq!(kind.matching_offer(&wheat, &bogus_second), Some(0));
    }
}
