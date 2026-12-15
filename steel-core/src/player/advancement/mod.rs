//! Player advancement progress, trigger dispatch, rewards, and visibility.

pub mod predicate;
pub mod progress;
pub mod rewards;
mod saving;
mod visibility_evaluator;

pub(crate) use saving::{PersistedAdvancements, PersistedAdvancementsRef};

use crate::entity::Entity;
use crate::player::Player;
use crate::player::advancement::rewards::grant_reward;
use predicate::TriggerContext;
use progress::{AdvancementProgress, AdvancementProgressMap};
use rustc_hash::FxHashSet;
use std::{sync::Arc, time::UNIX_EPOCH};
use steel_protocol::packets::game::{CSelectAdvancementsTab, CUpdateAdvancements};
use steel_registry::advancement::Advancement;
use steel_registry::advancement::registry::{
    AdvancementHandle, AdvancementNode, AdvancementRegistry,
};
use steel_registry::advancement::{AdvancementProgressData, Criteria};
use steel_registry::vanilla_game_rules::SHOW_ADVANCEMENT_MESSAGES;
use steel_registry::{REGISTRY, vanilla_criteria_triggers};
use steel_utils::Identifier;

/// Identifier-keyed advancement state that survives registry generation swaps.
#[derive(Debug, Clone)]
pub struct PlayerAdvancement {
    pub(crate) progress: AdvancementProgressMap,
    is_first_packet: bool,
    roots_to_update: FxHashSet<Identifier>,
    visible: FxHashSet<Identifier>,
    progress_changed: FxHashSet<Identifier>,
    pub last_selected_tab: Option<Identifier>,
    location_listeners: Vec<(Identifier, String)>,
    tick_listeners: Vec<(Identifier, String)>,
}

impl Default for PlayerAdvancement {
    fn default() -> Self {
        Self {
            is_first_packet: true,
            progress: AdvancementProgressMap::default(),
            roots_to_update: FxHashSet::default(),
            visible: FxHashSet::default(),
            progress_changed: FxHashSet::default(),
            last_selected_tab: None,
            location_listeners: Vec::new(),
            tick_listeners: Vec::new(),
        }
    }
}

impl PlayerAdvancement {
    fn tree_for(player: &Player) -> Arc<AdvancementRegistry> {
        Arc::clone(&player.data_resources().advancements)
    }

    /// Awards a criterion using its stable resource key, not pointer identity.
    pub(crate) fn award(
        &mut self,
        player: &Player,
        advancement: &Advancement,
        criterion: &str,
    ) -> bool {
        let key = advancement.key().clone();
        let progress = self.progress.get_mut_or_start_progress(advancement);
        let was_done = progress.is_done();
        if !progress.grant_progress(criterion) {
            return false;
        }
        self.progress_changed.insert(key.clone());
        if !was_done && progress.is_done() {
            grant_reward(player, advancement.rewards(), advancement);
            if let Some(display) = advancement.display()
                && display.announce_chat
                && player
                    .level()
                    .is_some_and(|level| level.get_game_rule(&SHOW_ADVANCEMENT_MESSAGES))
                && let Some(server) = player.try_server()
            {
                server.broadcast_system_chat(
                    &display
                        .frame_type
                        .create_announcement(advancement, player.display_name()),
                    None,
                );
            }
            self.mark_for_visibility_update(&key);
            self.rebuild_listeners(&Self::tree_for(player));
        }
        true
    }

    /// Dispatches a supported trigger across the active resource generation.
    pub fn trigger(&mut self, player: &Player, trigger: &Identifier) -> usize {
        self.trigger_with_context(player, trigger, &TriggerContext::default())
    }

    /// Fires `trigger` against predicates decoded during resource preparation.
    pub fn trigger_with_context(
        &mut self,
        player: &Player,
        trigger: &Identifier,
        context: &TriggerContext,
    ) -> usize {
        let block_location = trigger == &vanilla_criteria_triggers::ITEM_USED_ON_BLOCK
            || trigger == &vanilla_criteria_triggers::PLACED_BLOCK;
        let used_item = trigger == &vanilla_criteria_triggers::CONSUME_ITEM;
        let brewed_potion = trigger == &vanilla_criteria_triggers::BREWED_POTION;
        let changed_dimension = trigger == &vanilla_criteria_triggers::CHANGED_DIMENSION;
        let slept_in_bed = trigger == &vanilla_criteria_triggers::SLEPT_IN_BED;
        let nether_travel = trigger == &vanilla_criteria_triggers::NETHER_TRAVEL;
        if !block_location
            && !used_item
            && !brewed_potion
            && !changed_dimension
            && !slept_in_bed
            && !nether_travel
        {
            return 0;
        }
        if nether_travel && context.nether_route.is_none() {
            return 0;
        }
        if changed_dimension && (context.from_dimension.is_none() || context.to_dimension.is_none())
        {
            return 0;
        }
        let tree = Self::tree_for(player);
        let mut granted = 0;
        for advancement in tree.advancements() {
            let matching: Vec<String> = advancement
                .criteria_ids()
                .into_iter()
                .filter(|criterion_id| {
                    advancement
                        .get_criterion(criterion_id)
                        .is_some_and(|criterion| {
                            &criterion.id() == trigger
                                && criterion.instance().is_none_or(|instance| {
                                    if block_location {
                                        predicate::matches_block_location(instance, context)
                                    } else if used_item {
                                        predicate::matches_used_item(instance, context)
                                    } else if brewed_potion {
                                        predicate::matches_brewed_potion(instance, context)
                                    } else if changed_dimension {
                                        predicate::matches_changed_dimension(instance, context)
                                    } else if nether_travel {
                                        predicate::matches_nether_route(instance, context)
                                    } else {
                                        predicate::matches_unconditional_player_trigger(instance)
                                    }
                                })
                        })
                })
                .map(str::to_owned)
                .collect();
            for criterion_id in matching {
                if self.award(player, advancement, &criterion_id) {
                    granted += 1;
                }
            }
        }
        granted
    }

    /// Reconciles requirements, listeners, roots, and visibility after publication.
    pub fn reconcile(&mut self, tree: &Arc<AdvancementRegistry>) {
        let keys: Vec<Identifier> = self.progress.iter().map(|(key, _)| key.clone()).collect();
        for key in keys {
            if let Some(advancement) = tree.value_by_key(&key) {
                self.progress.reconcile(&key, &advancement);
                self.progress_changed.insert(key);
            }
        }
        self.rebuild_listeners(tree);
        self.visible.clear();
        self.roots_to_update.clear();
        self.roots_to_update
            .extend(tree.roots().iter().map(|root| root.value().key().clone()));
        if let Some(tab) = &self.last_selected_tab
            && tree
                .value_by_key(tab)
                .is_none_or(|advancement| !advancement.is_root())
        {
            self.last_selected_tab = None;
        }
        self.is_first_packet = true;
    }

    fn rebuild_listeners(&mut self, tree: &AdvancementRegistry) {
        self.tick_listeners.clear();
        self.location_listeners.clear();
        for advancement in tree.advancements() {
            if self
                .progress
                .get_progress(advancement)
                .is_some_and(AdvancementProgress::is_done)
            {
                continue;
            }
            for criterion in advancement.criteria_ids() {
                let Some(trigger) = advancement.get_criterion(criterion).map(|value| value.id())
                else {
                    continue;
                };
                if trigger == vanilla_criteria_triggers::TICK {
                    self.tick_listeners
                        .push((advancement.key().clone(), criterion.to_owned()));
                } else if trigger == vanilla_criteria_triggers::LOCATION {
                    self.location_listeners
                        .push((advancement.key().clone(), criterion.to_owned()));
                }
            }
        }
    }

    #[must_use]
    pub(crate) const fn has_location_or_tick_listeners(&self) -> bool {
        !self.location_listeners.is_empty() || !self.tick_listeners.is_empty()
    }

    pub fn trigger_tick(&mut self, player: &Player, context: &TriggerContext) -> usize {
        if self.tick_listeners.is_empty() {
            return 0;
        }
        let tree = Self::tree_for(player);
        let matching = Self::collect_matching_listeners(&tree, &self.tick_listeners, context);
        self.award_matching_listeners(player, &tree, matching)
    }

    pub fn trigger_location(&mut self, player: &Player, context: &TriggerContext) -> usize {
        if self.location_listeners.is_empty() {
            return 0;
        }
        let tree = Self::tree_for(player);
        let matching = Self::collect_matching_listeners(&tree, &self.location_listeners, context);
        self.award_matching_listeners(player, &tree, matching)
    }

    fn collect_matching_listeners(
        tree: &AdvancementRegistry,
        listeners: &[(Identifier, String)],
        context: &TriggerContext,
    ) -> Vec<(Identifier, String)> {
        listeners
            .iter()
            .filter(|(key, criterion_id)| {
                tree.value_by_key(key).is_some_and(|advancement| {
                    advancement
                        .get_criterion(criterion_id)
                        .and_then(|criterion| criterion.instance())
                        .is_none_or(|instance| predicate::matches(instance, context))
                })
            })
            .cloned()
            .collect()
    }

    fn award_matching_listeners(
        &mut self,
        player: &Player,
        tree: &AdvancementRegistry,
        matching: Vec<(Identifier, String)>,
    ) -> usize {
        let mut granted = 0;
        for (key, criterion_id) in matching {
            if let Some(advancement) = tree.value_by_key(&key)
                && self.award(player, &advancement, &criterion_id)
            {
                granted += 1;
            }
        }
        granted
    }

    pub fn revoke(&mut self, advancement: &Advancement, criterion: &str) -> bool {
        let key = advancement.key().clone();
        let progress = self.progress.get_mut_or_start_progress(advancement);
        let was_done = progress.is_done();
        if !progress.revoke_progress(criterion) {
            return false;
        }
        self.progress_changed.insert(key.clone());
        if was_done && !progress.is_done() {
            self.mark_for_visibility_update(&key);
        }
        true
    }

    fn mark_for_visibility_update(&mut self, advancement: &Identifier) {
        self.roots_to_update.insert(advancement.clone());
    }

    fn update_tree_visibility(
        &mut self,
        tree: &AdvancementRegistry,
        root: &Identifier,
        added: &mut Vec<AdvancementNode>,
        removed: &mut Vec<Identifier>,
    ) {
        visibility_evaluator::evaluate_visibility(
            tree,
            root,
            self,
            &mut |player_advancement, node| {
                player_advancement
                    .progress
                    .get_mut_or_start_progress(&node.value())
                    .is_done()
            },
            &mut |player_advancement, node, should_be_visible| {
                let key = node.value().key().clone();
                if should_be_visible {
                    if player_advancement.visible.insert(key.clone()) {
                        if player_advancement.progress.has_progress(&node.value()) {
                            player_advancement.progress_changed.insert(key);
                        }
                        added.push(node);
                    }
                } else if player_advancement.visible.remove(&key) {
                    removed.push(key);
                }
            },
        );
    }

    /// Sends one coherent advancement tree generation to the client.
    pub fn flush_dirty(&mut self, player: &Player, show_advancement: bool) {
        if !self.is_first_packet
            && self.roots_to_update.is_empty()
            && self.progress_changed.is_empty()
        {
            return;
        }
        let tree = Self::tree_for(player);
        if self.is_first_packet && self.roots_to_update.is_empty() {
            self.roots_to_update
                .extend(tree.roots().iter().map(|root| root.value().key().clone()));
        }
        let roots: Vec<Identifier> = self
            .roots_to_update
            .drain()
            .map(|key| tree.root_key(&key).unwrap_or(key))
            .collect::<FxHashSet<_>>()
            .into_iter()
            .collect();
        let mut added = Vec::new();
        let mut removed = Vec::new();
        for root in roots {
            self.update_tree_visibility(&tree, &root, &mut added, &mut removed);
        }
        let changed = std::mem::take(&mut self.progress_changed);
        let mut progress = Vec::new();
        for key in changed {
            if self.visible.contains(&key)
                && let Some(value) = self.progress.get_progress_by_key(&key)
            {
                progress.push(AdvancementProgressData {
                    id: key,
                    progress: value
                        .criteria()
                        .iter()
                        .map(|(criterion, state)| Criteria {
                            criterion_id: criterion.clone(),
                            achieve_date: state.0.map(|time| {
                                time.duration_since(UNIX_EPOCH)
                                    .map_or(0, |duration| duration.as_millis() as i64)
                            }),
                        })
                        .collect(),
                });
            }
        }
        let reset = self.is_first_packet;
        if reset || !progress.is_empty() || !added.is_empty() || !removed.is_empty() {
            player.send_packet(CUpdateAdvancements::new(
                reset,
                added,
                progress,
                removed,
                show_advancement,
            ));
        }
        self.is_first_packet = false;
    }

    pub fn set_selected_tab(&mut self, player: &Player, advancement: Option<AdvancementHandle>) {
        let next = advancement
            .filter(|value| value.is_root() && value.display().is_some())
            .map(|value| value.key().clone());
        if self.last_selected_tab != next {
            self.last_selected_tab = next.clone();
            player.send_packet(CSelectAdvancementsTab::new(next));
        }
    }

    pub(crate) fn persisted_progress(&self) -> Vec<(Identifier, AdvancementProgress)> {
        self.progress
            .iter()
            .filter(|(_, progress)| progress.has_progress())
            .map(|(key, progress)| (key.clone(), progress.clone()))
            .collect()
    }

    pub(crate) fn apply_persisted_progress(
        &mut self,
        tree: &AdvancementRegistry,
        entries: impl IntoIterator<Item = (Identifier, AdvancementProgress)>,
    ) {
        self.progress.clear();
        self.visible.clear();
        self.roots_to_update.clear();
        self.progress_changed.clear();
        self.last_selected_tab = None;
        self.is_first_packet = true;
        for (advancement_id, progress) in entries {
            let Some(advancement) = tree.value_by_key(&advancement_id) else {
                tracing::warn!(
                    "Ignored advancement '{}' in saved progress - it doesn't exist anymore?",
                    advancement_id
                );
                continue;
            };
            self.progress.start_progress(&advancement, progress);
            self.progress_changed.insert(advancement_id.clone());
            self.mark_for_visibility_update(&advancement_id);
        }
        self.rebuild_listeners(tree);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use steel_registry::init_vanilla_registry;

    #[test]
    fn persisted_progress_skips_advancements_without_progress() {
        init_vanilla_registry();
        let advancement = REGISTRY.advancements.advancements()[0].clone();
        let untouched = REGISTRY.advancements.advancements()[1].clone();
        let criterion = advancement
            .requirements()
            .names()
            .into_iter()
            .next()
            .unwrap();
        let mut state = PlayerAdvancement::default();
        state
            .progress
            .get_mut_or_start_progress(&advancement)
            .grant_progress(&criterion);
        state
            .progress
            .get_mut_or_start_progress(&untouched)
            .grant_progress("steel_never_completed");
        let persisted = state.persisted_progress();
        assert_eq!(persisted.len(), 1);
        assert_eq!(persisted[0].0, *advancement.key());
    }

    #[test]
    fn apply_persisted_progress_restores_by_identifier() {
        init_vanilla_registry();
        let advancement = REGISTRY.advancements.advancements()[0].clone();
        let criterion = advancement
            .requirements()
            .names()
            .into_iter()
            .next()
            .unwrap();
        let mut source = PlayerAdvancement::default();
        source
            .progress
            .get_mut_or_start_progress(&advancement)
            .grant_progress(&criterion);
        let mut restored = PlayerAdvancement {
            is_first_packet: false,
            ..PlayerAdvancement::default()
        };
        restored.apply_persisted_progress(&REGISTRY.advancements, source.persisted_progress());
        assert!(restored.is_first_packet);
        assert!(
            restored
                .progress
                .get_progress(&advancement)
                .unwrap()
                .is_done()
                || restored
                    .progress
                    .get_progress(&advancement)
                    .unwrap()
                    .has_progress()
        );
    }

    #[test]
    fn apply_persisted_progress_ignores_unknown_advancements() {
        init_vanilla_registry();
        let mut state = PlayerAdvancement::default();
        state.apply_persisted_progress(
            &REGISTRY.advancements,
            [(
                Identifier::vanilla_static("steel_unknown"),
                AdvancementProgress::default(),
            )],
        );
        assert!(state.progress.is_empty());
    }
}
