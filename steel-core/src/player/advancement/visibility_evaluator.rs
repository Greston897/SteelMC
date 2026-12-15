use crate::player::advancement::PlayerAdvancement;
use steel_registry::advancement::Advancement;
use steel_registry::advancement::registry::{AdvancementNode, AdvancementRegistry};
use steel_utils::Identifier;

static VISIBILITY_DEPTH: usize = 3;

fn evaluate_visibility_rule(advancement: &Advancement, is_done: bool) -> VisibilityRule {
    let display = advancement.display();
    display.map_or(VisibilityRule::Hide, |display| {
        if is_done {
            VisibilityRule::Show
        } else if display.hidden {
            VisibilityRule::Hide
        } else {
            VisibilityRule::NoChange
        }
    })
}

/// `ascendants` acts as a stack; only the nearest three rules affect visibility.
fn evaluate_visibility_for_unfinished_node(ascendants: &[VisibilityRule]) -> bool {
    for visibility in ascendants.iter().rev().take(VISIBILITY_DEPTH) {
        match visibility {
            VisibilityRule::Show => return true,
            VisibilityRule::Hide => return false,
            VisibilityRule::NoChange => {}
        }
    }
    false
}

fn evaluate_node(
    tree: &AdvancementRegistry,
    node_index: usize,
    player_advancement: &mut PlayerAdvancement,
    ascendants: &mut Vec<VisibilityRule>,
    is_done_test: &mut impl FnMut(&mut PlayerAdvancement, &AdvancementNode) -> bool,
    output: &mut impl FnMut(&mut PlayerAdvancement, AdvancementNode, bool),
) -> bool {
    let Some(node) = tree.get_by_idx(node_index) else {
        return false;
    };
    let is_self_done = is_done_test(player_advancement, node);
    let descendant_visibility = evaluate_visibility_rule(&node.value(), is_self_done);
    let mut is_self_or_descendant_done = is_self_done;
    ascendants.push(descendant_visibility);
    for child in node.children() {
        is_self_or_descendant_done |= evaluate_node(
            tree,
            child,
            player_advancement,
            ascendants,
            is_done_test,
            output,
        );
    }
    let visibility =
        is_self_or_descendant_done || evaluate_visibility_for_unfinished_node(ascendants);
    ascendants.pop();
    output(player_advancement, node.clone(), visibility);
    is_self_or_descendant_done
}

pub(crate) fn evaluate_visibility(
    tree: &AdvancementRegistry,
    root: &Identifier,
    player_advancement: &mut PlayerAdvancement,
    is_done: &mut impl FnMut(&mut PlayerAdvancement, &AdvancementNode) -> bool,
    output: &mut impl FnMut(&mut PlayerAdvancement, AdvancementNode, bool),
) -> bool {
    let Some(root_index) = tree
        .nodes()
        .iter()
        .position(|node| node.value().key() == root)
    else {
        return false;
    };
    evaluate_node(
        tree,
        root_index,
        player_advancement,
        &mut Vec::new(),
        is_done,
        output,
    )
}

#[derive(PartialEq, Eq, Copy, Clone)]
pub(super) enum VisibilityRule {
    Show,
    Hide,
    NoChange,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unfinished_node_visibility_respects_vanilla_depth_and_precedence() {
        assert!(!evaluate_visibility_for_unfinished_node(&[]));
        assert!(evaluate_visibility_for_unfinished_node(&[
            VisibilityRule::Show,
        ]));
        assert!(evaluate_visibility_for_unfinished_node(&[
            VisibilityRule::Show,
            VisibilityRule::NoChange,
            VisibilityRule::NoChange,
        ]));
        // Beyond VISIBILITY_DEPTH (3), an ancestor Show no longer reveals descendants.
        assert!(!evaluate_visibility_for_unfinished_node(&[
            VisibilityRule::Show,
            VisibilityRule::NoChange,
            VisibilityRule::NoChange,
            VisibilityRule::NoChange,
        ]));
        // A nearer Hide overrides an earlier Show within the window.
        assert!(!evaluate_visibility_for_unfinished_node(&[
            VisibilityRule::Show,
            VisibilityRule::Hide,
            VisibilityRule::NoChange,
        ]));
        // A nearer Show overrides an earlier Hide.
        assert!(evaluate_visibility_for_unfinished_node(&[
            VisibilityRule::Hide,
            VisibilityRule::Show,
            VisibilityRule::NoChange,
        ]));
    }
}
