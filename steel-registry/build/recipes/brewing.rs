//! Generator for 26.3 `minecraft:brewing` datapack recipes.

use proc_macro2::TokenStream;
use quote::quote;
use serde_json::Value;

use super::shared::{field, identifier_tokens, ingredient_tokens, result_tokens, vanilla_ident};

pub(super) fn generate(value: &Value) -> TokenStream {
    let input = potion_ingredient_tokens(field(value, "input"));
    let reagent = potion_ingredient_tokens(field(value, "reagent"));
    let output = result_tokens(field(value, "output"));
    quote! {
        BrewingRecipe {
            properties: RecipeProperties::special(),
            input: #input,
            reagent: #reagent,
            output: #output,
        }
    }
}

fn potion_ingredient_tokens(value: &Value) -> TokenStream {
    let object = value
        .as_object()
        .unwrap_or_else(|| panic!("Potion ingredient is not an object: {value}"));
    assert!(
        object
            .keys()
            .all(|key| key == "item" || key == "potion_contents"),
        "Unsupported potion ingredient fields {object:?}"
    );
    let ingredient = ingredient_tokens(field(value, "item"));
    let potions = value.get("potion_contents").map_or_else(
        || quote! { None },
        |predicate| {
            let predicate = potions_predicate_tokens(predicate);
            quote! { Some(#predicate) }
        },
    );
    quote! {
        PotionIngredient {
            ingredient: #ingredient,
            potions: #potions,
        }
    }
}

fn potions_predicate_tokens(value: &Value) -> TokenStream {
    let object = value
        .as_object()
        .unwrap_or_else(|| panic!("Potions predicate is not an object: {value}"));
    assert!(
        object.len() == 1 && object.contains_key("potions"),
        "PotionsPredicate.effects is not supported by the static brewing model: {object:?}"
    );
    match &object["potions"] {
        Value::String(holder) => {
            if let Some(tag) = holder.strip_prefix('#') {
                let tag = identifier_tokens(tag);
                quote! { PotionsPredicate::Tag(#tag) }
            } else {
                let potion = vanilla_ident(holder);
                quote! { PotionsPredicate::Single(&vanilla_potions::#potion) }
            }
        }
        Value::Array(holders) => {
            let potions: Vec<_> = holders
                .iter()
                .map(|holder| {
                    let holder = holder.as_str().unwrap_or_else(|| {
                        panic!("Potion holder-set entry is not a string: {holder}")
                    });
                    assert!(
                        !holder.starts_with('#'),
                        "A potion holder-set choice cannot contain a nested tag: {holder}"
                    );
                    let potion = vanilla_ident(holder);
                    quote! { &vanilla_potions::#potion }
                })
                .collect();
            quote! {
                PotionsPredicate::Choice(Box::leak(
                    vec![#(#potions),*].into_boxed_slice(),
                ))
            }
        }
        other => panic!("Unsupported potion holder set: {other}"),
    }
}
