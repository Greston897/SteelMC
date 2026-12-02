//! Vanilla `/effect` command.

use steel_registry::mob_effect::MobEffectRef;
use steel_utils::Identifier;
use text_components::TextComponent;

use super::super::{
    brigadier::{ArgumentType, CommandNodeBuilder, CommandSyntaxError},
    execution::{
        CommandSource, SteelArgumentType, SteelCommandContext, SteelCommandRuntime, argument,
        literal,
    },
    registration::CommandRegistration,
};
use crate::behavior::MOB_EFFECT_BEHAVIORS;
use crate::entity::MobEffectInstance;
use crate::entity::SharedEntity;
use steel_registry::{REGISTRY, RegistryExt as _, vanilla_mob_effects};

/// Vanilla `MobEffectInstance.INFINITE_DURATION`.
const INFINITE_DURATION: i32 = -1;

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("effect"), |_| command())
}

fn command() -> CommandNodeBuilder<CommandSource, SteelCommandRuntime> {
    literal("effect")
        .then(
            literal("give").then(
                argument("targets", SteelArgumentType::entities()).then(
                    argument("effect", SteelArgumentType::identifier())
                        .executes(give_default)
                        .then(
                            argument("seconds", ArgumentType::integer(1, 1_000_000))
                                .executes(|context| give(context, false))
                                .then(
                                    argument("amplifier", ArgumentType::integer(0, 255))
                                        .executes(|context| give(context, false))
                                        .then(
                                            argument("hideParticles", ArgumentType::bool())
                                                .executes(|context| give(context, false)),
                                        ),
                                ),
                        )
                        .then(
                            literal("infinite").executes(give_infinite).then(
                                argument("amplifier", ArgumentType::integer(0, 255))
                                    .executes(give_infinite)
                                    .then(
                                        argument("hideParticles", ArgumentType::bool())
                                            .executes(give_infinite),
                                    ),
                            ),
                        ),
                ),
            ),
        )
        .then(
            literal("clear").executes(clear_self).then(
                argument("targets", SteelArgumentType::entities())
                    .executes(clear_all)
                    .then(argument("effect", SteelArgumentType::identifier()).executes(clear_one)),
            ),
        )
}

fn effect_of(
    context: &SteelCommandContext<CommandSource>,
) -> Result<MobEffectRef, CommandSyntaxError> {
    let key = context.identifier("effect")?;
    REGISTRY
        .mob_effects
        .by_key(key)
        .ok_or_else(|| CommandSyntaxError::dynamic(format!("Unknown effect '{key}'")))
}

fn is_instantaneous(effect: MobEffectRef) -> bool {
    MOB_EFFECT_BEHAVIORS
        .0
        .get()
        .is_some_and(|registry| registry.get_behavior(effect).as_instantaneous().is_some())
        || effect == vanilla_mob_effects::INSTANT_HEALTH
        || effect == vanilla_mob_effects::INSTANT_DAMAGE
        || effect == vanilla_mob_effects::SATURATION
}

fn give_default(context: &SteelCommandContext<CommandSource>) -> Result<i32, CommandSyntaxError> {
    let effect = effect_of(context)?;
    // Vanilla `EffectCommands`: default duration is 1 tick for instantaneous effects, 30 seconds otherwise.
    let duration = if is_instantaneous(effect) { 1 } else { 30 * 20 };
    apply(context, effect, duration, 0, false)
}

fn targets(
    context: &SteelCommandContext<CommandSource>,
) -> Result<Vec<SharedEntity>, CommandSyntaxError> {
    context.entities("targets")
}

fn give(
    context: &SteelCommandContext<CommandSource>,
    _default: bool,
) -> Result<i32, CommandSyntaxError> {
    let effect = effect_of(context)?;
    let seconds = context.integer("seconds")?;
    let amplifier = context.integer("amplifier").unwrap_or(0);
    let hide_particles = context.boolean("hideParticles").unwrap_or(false);
    // Vanilla `EffectCommands.giveEffect`: instantaneous effects take raw ticks,
    // non-instantaneous effects multiply seconds by 20.
    let duration = if is_instantaneous(effect) {
        seconds
    } else {
        seconds.saturating_mul(20)
    };
    apply(context, effect, duration, amplifier, hide_particles)
}

fn give_infinite(context: &SteelCommandContext<CommandSource>) -> Result<i32, CommandSyntaxError> {
    let effect = effect_of(context)?;
    let amplifier = context.integer("amplifier").unwrap_or(0);
    let hide = context.boolean("hideParticles").unwrap_or(false);
    apply(context, effect, INFINITE_DURATION, amplifier, hide)
}

fn command_error(message: &'static str) -> CommandSyntaxError {
    CommandSyntaxError::dynamic(message)
}

fn apply(
    context: &SteelCommandContext<CommandSource>,
    effect: MobEffectRef,
    duration: i32,
    amplifier: i32,
    hide_particles: bool,
) -> Result<i32, CommandSyntaxError> {
    let entities = targets(context)?;
    let mut applied = 0;
    let behaviors_ready = MOB_EFFECT_BEHAVIORS.0.get().is_some();
    for entity in entities {
        let Some(living) = entity.as_living_entity() else {
            continue;
        };
        let instance = MobEffectInstance::with_duration(effect, duration, amplifier)
            .with_visible(!hide_particles);
        // Route through `LivingEntity::add_mob_effect` so vanilla `can_be_affected`,
        // `on_effect_added`, `on_effect_started` (e.g. Absorption hearts), and
        // `effects_changed` advancement triggers all execute.
        let accepted = if behaviors_ready {
            living.add_mob_effect(instance)
        } else {
            living.living_base().add_mob_effect(instance).changed()
        };
        if accepted {
            applied += 1;
        }
    }
    if applied == 0 {
        return Err(CommandSyntaxError::dynamic("No entity accepted the effect"));
    }
    context.source().send_success(
        &TextComponent::plain(format!("Applied {} to {applied} entities", effect.key.path)),
        false,
    );
    Ok(applied)
}

fn clear_one(context: &SteelCommandContext<CommandSource>) -> Result<i32, CommandSyntaxError> {
    let effect = effect_of(context)?;
    let entities = targets(context)?;
    let mut cleared = 0;
    for entity in entities {
        let Some(living) = entity.as_living_entity() else {
            continue;
        };
        if living.remove_mob_effect(effect) {
            cleared += 1;
        }
    }
    if cleared == 0 {
        return Err(command_error("Target doesn't have the requested effect"));
    }
    context.source().send_success(
        &TextComponent::plain(format!(
            "Removed {} from {cleared} entities",
            effect.key.path
        )),
        false,
    );
    Ok(cleared)
}

fn clear_self(context: &SteelCommandContext<CommandSource>) -> Result<i32, CommandSyntaxError> {
    let Some(entity) = context.source().entity() else {
        return Err(command_error("No target entity"));
    };
    let Some(living) = entity.as_living_entity() else {
        return Err(command_error("Target is not a living entity"));
    };
    let effects = living.active_mob_effects();
    let mut cleared = 0;
    for effect in effects {
        if living.remove_mob_effect(effect.effect()) {
            cleared += 1;
        }
    }
    if cleared == 0 {
        return Err(command_error("Target has no effects to remove"));
    }
    context.source().send_success(
        &TextComponent::plain("Removed every effect from 1 entity"),
        false,
    );
    Ok(cleared)
}

fn clear_all(context: &SteelCommandContext<CommandSource>) -> Result<i32, CommandSyntaxError> {
    let entities = targets(context)?;
    let mut cleared = 0;
    for entity in entities {
        let Some(living) = entity.as_living_entity() else {
            continue;
        };
        let effects = living.active_mob_effects();
        let mut removed_any = false;
        for effect in effects {
            if living.remove_mob_effect(effect.effect()) {
                removed_any = true;
            }
        }
        if removed_any {
            cleared += 1;
        }
    }
    if cleared == 0 {
        return Err(command_error("Targets have no effects to remove"));
    }
    context.source().send_success(
        &TextComponent::plain(format!("Removed every effect from {cleared} entities")),
        false,
    );
    Ok(cleared)
}
