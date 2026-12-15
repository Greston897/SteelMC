//! Off-tick data-pack JSON decoding into the same typed recipes as codegen.
//!
//! The functions in this module never run while matching a crafting grid or a
//! block entity. They resolve registry and item-tag references while a reload is
//! prepared and return owned `Arc<Recipe<…>>` entries for the next generation.

use std::{str::FromStr, sync::Arc};

use serde_json::{Map, Value};
use steel_utils::Identifier;

use crate::{
    ItemStackTemplate, REGISTRY, RegistryExt as _,
    data_components::vanilla_components::FireworkExplosionShape, items::ItemRef,
};

use super::{
    BannerDuplicateRecipe, BookCloningRecipe, BrewingRecipe, CookingBookCategory, CookingRecipe,
    CraftingBookCategory, CraftingRecipe, DecoratedPotRecipe, DyeRecipe, FireworkRocketRecipe,
    FireworkStarFadeRecipe, FireworkStarRecipe, ImbueRecipe, Ingredient, MapExtendingRecipe,
    PlacementInfo, PotionIngredient, PotionsPredicate, Recipe, RecipeBookCategoryKind,
    RecipeBookProperties, RecipeProperties, RecipeRegistry, RepairItemRecipe, ShapedRecipe,
    ShapelessRecipe, ShieldDecorationRecipe, SmithingRecipe, SmithingTransformRecipe,
    SmithingTrimRecipe, StonecuttingRecipe, TransmuteRecipe, vanilla_recipe_types,
};

/// Decodes, validates and installs one `recipe/*.json` resource.
///
/// `resolve_item_tag` must read the tag membership prepared for the *same*
/// reload generation. Returning `None` rejects a missing required tag; an empty
/// existing tag is retained as a valid, non-matching holder set.
///
/// # Errors
/// Returns a resource-local diagnostic without modifying `registry` if JSON,
/// a referenced registry object, or a persistent item component is invalid.
pub fn load_data_pack_recipe(
    registry: &mut RecipeRegistry,
    key: Identifier,
    value: &Value,
    mut resolve_item_tag: impl FnMut(&Identifier) -> Option<Vec<ItemRef>>,
) -> Result<(), String> {
    let object = value
        .as_object()
        .ok_or_else(|| "recipe root must be an object".to_owned())?;
    let serializer = identifier(string_field(object, "type")?)?;
    if serializer.namespace.as_ref() != "minecraft" {
        return Err(format!("unknown recipe serializer {serializer}"));
    }

    // Decode completely before mutating the preparation registry. In
    // particular, a bad component in an overriding recipe cannot erase the
    // earlier pack's valid recipe within this candidate generation.
    enum Decoded {
        Crafting(super::CraftingRecipe),
        Cooking(
            &'static super::RecipeType<CookingRecipe, super::SingleItemRecipeInput>,
            CookingRecipe,
        ),
        Stonecutting(StonecuttingRecipe),
        Smithing(SmithingRecipe),
        Brewing(BrewingRecipe),
    }

    let mut ingredients = |value: &Value| decode_ingredient(value, &mut resolve_item_tag);
    let decoded = match serializer.path.as_ref() {
        "crafting_shaped" => {
            let rows = array_field(object, "pattern")?;
            if rows.is_empty() || rows.len() > 3 {
                return Err("shaped recipe pattern must have 1..=3 rows".to_owned());
            }
            let mut parsed_rows = Vec::with_capacity(rows.len());
            let mut width = 0_usize;
            for row in rows {
                let row = row
                    .as_str()
                    .ok_or_else(|| "shaped recipe pattern row must be a string".to_owned())?;
                let chars: Vec<char> = row.chars().collect();
                width = width.max(chars.len());
                parsed_rows.push(chars);
            }
            if width == 0 || width > 3 {
                return Err("shaped recipe pattern width must be 1..=3".to_owned());
            }
            let key_map = object_field(object, "key")?;
            let height = parsed_rows.len();
            let mut pattern = Vec::with_capacity(width * height);
            for row in parsed_rows {
                for column in 0..width {
                    let character = row.get(column).copied().unwrap_or(' ');
                    if character == ' ' {
                        pattern.push(Ingredient::Empty);
                    } else {
                        let encoded = character.to_string();
                        let ingredient = key_map.get(&encoded).ok_or_else(|| {
                            format!("shaped pattern references missing key {character}")
                        })?;
                        pattern.push(ingredients(ingredient)?);
                    }
                }
            }
            Decoded::Crafting(CraftingRecipe::Shaped(ShapedRecipe::new(
                book_properties(object, crafting_category(object)?)?,
                width,
                height,
                pattern.into_boxed_slice(),
                decode_result(field(object, "result")?)?,
            )))
        }
        "crafting_shapeless" => {
            let raw = array_field(object, "ingredients")?;
            if raw.is_empty() || raw.len() > 9 {
                return Err("shapeless recipe must have 1..=9 ingredients".to_owned());
            }
            let list = raw
                .iter()
                .map(&mut ingredients)
                .collect::<Result<Vec<_>, _>>()?;
            Decoded::Crafting(CraftingRecipe::Shapeless(ShapelessRecipe::new(
                book_properties(object, crafting_category(object)?)?,
                list.into_boxed_slice(),
                decode_result(field(object, "result")?)?,
            )))
        }
        "crafting_transmute" => {
            let input = ingredients(field(object, "input")?)?;
            let material = ingredients(field(object, "material")?)?;
            let (minimum, maximum) = match object.get("material_count") {
                Some(bounds) => (usize_field(bounds, "min")?, usize_field(bounds, "max")?),
                None => (1, 1),
            };
            if minimum > maximum || maximum > 8 {
                return Err("transmute material_count must satisfy 0..=min<=max<=8".to_owned());
            }
            let mut properties = book_properties(object, crafting_category(object)?)?;
            let mut placement = Vec::with_capacity(1 + maximum);
            placement.push(input.clone());
            placement.extend((0..maximum).map(|_| material.clone()));
            properties.placement = Some(PlacementInfo::from_ingredients(&placement));
            Decoded::Crafting(CraftingRecipe::Transmute(TransmuteRecipe {
                properties,
                input,
                material,
                min_material_count: minimum,
                max_material_count: maximum,
                result: decode_optional_result(field(object, "result")?)?,
                add_material_count_to_result: optional_bool(
                    object,
                    "add_material_count_to_result",
                    false,
                )?,
            }))
        }
        "crafting_dye" => {
            let target = ingredients(field(object, "target")?)?;
            let dye = ingredients(field(object, "dye")?)?;
            let mut properties = book_properties(object, crafting_category(object)?)?;
            properties.placement = Some(PlacementInfo::from_ingredients(&[
                target.clone(),
                dye.clone(),
            ]));
            Decoded::Crafting(CraftingRecipe::Dye(DyeRecipe {
                properties,
                target,
                dye,
                result: decode_result(field(object, "result")?)?,
            }))
        }
        "crafting_decorated_pot" => {
            Decoded::Crafting(CraftingRecipe::DecoratedPot(DecoratedPotRecipe {
                properties: RecipeProperties::special(),
                back: ingredients(field(object, "back")?)?,
                left: ingredients(field(object, "left")?)?,
                right: ingredients(field(object, "right")?)?,
                front: ingredients(field(object, "front")?)?,
                result: decode_result(field(object, "result")?)?,
            }))
        }
        "crafting_imbue" => {
            let source = ingredients(field(object, "source")?)?;
            let material = ingredients(field(object, "material")?)?;
            let mut properties = book_properties(object, crafting_category(object)?)?;
            properties.placement = Some(PlacementInfo::from_ingredients(&[
                material.clone(),
                material.clone(),
                material.clone(),
                material.clone(),
                source.clone(),
                material.clone(),
                material.clone(),
                material.clone(),
                material.clone(),
            ]));
            Decoded::Crafting(CraftingRecipe::Imbue(ImbueRecipe {
                properties,
                source,
                material,
                result: decode_result(field(object, "result")?)?,
            }))
        }
        "crafting_special_bannerduplicate" => {
            Decoded::Crafting(CraftingRecipe::BannerDuplicate(BannerDuplicateRecipe {
                properties: RecipeProperties::special(),
                banner: ingredients(field(object, "banner")?)?,
                result: decode_result(field(object, "result")?)?,
            }))
        }
        "crafting_special_bookcloning" => {
            let (min_generation, max_generation) = match object.get("allowed_generations") {
                Some(bounds) => (int_field(bounds, "min")?, int_field(bounds, "max")?),
                None => (0, 1),
            };
            if min_generation < 0 || min_generation > max_generation || max_generation > 3 {
                return Err("book cloning allowed_generations is outside 0..=3".to_owned());
            }
            Decoded::Crafting(CraftingRecipe::BookCloning(BookCloningRecipe {
                properties: RecipeProperties::special(),
                source: ingredients(field(object, "source")?)?,
                material: ingredients(field(object, "material")?)?,
                min_generation,
                max_generation,
                result: decode_result(field(object, "result")?)?,
            }))
        }
        "crafting_special_firework_rocket" => {
            Decoded::Crafting(CraftingRecipe::FireworkRocket(FireworkRocketRecipe {
                properties: RecipeProperties::special(),
                shell: ingredients(field(object, "shell")?)?,
                fuel: ingredients(field(object, "fuel")?)?,
                star: ingredients(field(object, "star")?)?,
                result: decode_result(field(object, "result")?)?,
            }))
        }
        "crafting_special_firework_star" => {
            let shapes = object_field(object, "shapes")?
                .iter()
                .map(|(shape, ingredient)| {
                    let shape = match shape.as_str() {
                        "small_ball" => FireworkExplosionShape::SmallBall,
                        "large_ball" => FireworkExplosionShape::LargeBall,
                        "star" => FireworkExplosionShape::Star,
                        "creeper" => FireworkExplosionShape::Creeper,
                        "burst" => FireworkExplosionShape::Burst,
                        _ => return Err(format!("unknown firework shape {shape}")),
                    };
                    Ok((shape, ingredients(ingredient)?))
                })
                .collect::<Result<Vec<_>, String>>()?;
            Decoded::Crafting(CraftingRecipe::FireworkStar(FireworkStarRecipe {
                properties: RecipeProperties::special(),
                shapes: shapes.into_boxed_slice(),
                trail: ingredients(field(object, "trail")?)?,
                twinkle: ingredients(field(object, "twinkle")?)?,
                fuel: ingredients(field(object, "fuel")?)?,
                dye: ingredients(field(object, "dye")?)?,
                result: decode_result(field(object, "result")?)?,
            }))
        }
        "crafting_special_firework_star_fade" => {
            Decoded::Crafting(CraftingRecipe::FireworkStarFade(FireworkStarFadeRecipe {
                properties: RecipeProperties::special(),
                target: ingredients(field(object, "target")?)?,
                dye: ingredients(field(object, "dye")?)?,
                result: decode_result(field(object, "result")?)?,
            }))
        }
        "crafting_special_mapextending" => {
            Decoded::Crafting(CraftingRecipe::MapExtending(MapExtendingRecipe {
                properties: RecipeProperties::special(),
                map: ingredients(field(object, "map")?)?,
                material: ingredients(field(object, "material")?)?,
                result: decode_optional_result(field(object, "result")?)?,
            }))
        }
        "crafting_special_repairitem" => {
            Decoded::Crafting(CraftingRecipe::RepairItem(RepairItemRecipe {
                properties: RecipeProperties::special(),
            }))
        }
        "crafting_special_shielddecoration" => {
            Decoded::Crafting(CraftingRecipe::ShieldDecoration(ShieldDecorationRecipe {
                properties: RecipeProperties::special(),
                banner: ingredients(field(object, "banner")?)?,
                target: ingredients(field(object, "target")?)?,
                result: decode_result(field(object, "result")?)?,
            }))
        }
        "smelting" | "blasting" | "smoking" | "campfire_cooking" => {
            let (recipe_type, default_time) = match serializer.path.as_ref() {
                "smelting" => (&vanilla_recipe_types::SMELTING, 200),
                "blasting" => (&vanilla_recipe_types::BLASTING, 100),
                "smoking" => (&vanilla_recipe_types::SMOKING, 100),
                _ => (&vanilla_recipe_types::CAMPFIRE_COOKING, 100),
            };
            let ingredient = ingredients(field(object, "ingredient")?)?;
            let mut properties = book_properties(object, cooking_category(object)?)?;
            properties.placement = Some(PlacementInfo::from_ingredient(ingredient.clone()));
            let experience = match object.get("experience") {
                Some(value) => value
                    .as_f64()
                    .filter(|number| number.is_finite() && *number >= 0.0)
                    .ok_or_else(|| {
                        "cooking experience must be a finite non-negative number".to_owned()
                    })? as f32,
                None => 0.0,
            };
            let cooking_time = match object.get("cookingtime") {
                Some(value) => i32::try_from(
                    value
                        .as_i64()
                        .ok_or_else(|| "cookingtime must be an integer".to_owned())?,
                )
                .map_err(|_| "cookingtime is outside i32".to_owned())?,
                None => default_time,
            };
            if cooking_time < 0 {
                return Err("cookingtime must be non-negative".to_owned());
            }
            Decoded::Cooking(
                recipe_type,
                CookingRecipe {
                    properties,
                    ingredient,
                    result: decode_result(field(object, "result")?)?,
                    experience,
                    cooking_time,
                },
            )
        }
        "stonecutting" => {
            let ingredient = ingredients(field(object, "ingredient")?)?;
            let mut properties = book_properties(object, RecipeBookCategoryKind::Stonecutter)?;
            properties.placement = Some(PlacementInfo::from_ingredient(ingredient.clone()));
            Decoded::Stonecutting(StonecuttingRecipe {
                properties,
                ingredient,
                result: decode_result(field(object, "result")?)?,
            })
        }
        "smithing_transform" => {
            let template = optional_ingredient(object.get("template"), &mut ingredients)?;
            let base = ingredients(field(object, "base")?)?;
            let addition = optional_ingredient(object.get("addition"), &mut ingredients)?;
            let mut properties = book_properties(object, RecipeBookCategoryKind::Smithing)?;
            properties.placement = Some(PlacementInfo::from_optional_ingredients(&[
                template.clone().unwrap_or(Ingredient::Empty),
                base.clone(),
                addition.clone().unwrap_or(Ingredient::Empty),
            ]));
            Decoded::Smithing(SmithingRecipe::Transform(SmithingTransformRecipe {
                properties,
                template,
                base,
                addition,
                result: decode_result(field(object, "result")?)?,
            }))
        }
        "smithing_trim" => {
            let template = ingredients(field(object, "template")?)?;
            let base = ingredients(field(object, "base")?)?;
            let addition = ingredients(field(object, "addition")?)?;
            let pattern_key = identifier(string_field(object, "pattern")?)?;
            let pattern = REGISTRY
                .trim_patterns
                .by_key(&pattern_key)
                .ok_or_else(|| format!("unknown trim pattern {pattern_key}"))?;
            let mut properties = book_properties(object, RecipeBookCategoryKind::Smithing)?;
            properties.placement = Some(PlacementInfo::from_ingredients(&[
                template.clone(),
                base.clone(),
                addition.clone(),
            ]));
            Decoded::Smithing(SmithingRecipe::Trim(SmithingTrimRecipe {
                properties,
                template,
                base,
                addition,
                pattern,
            }))
        }
        "brewing" => Decoded::Brewing(BrewingRecipe {
            properties: RecipeProperties::special(),
            input: decode_potion_ingredient(field(object, "input")?, &mut ingredients)?,
            reagent: decode_potion_ingredient(field(object, "reagent")?, &mut ingredients)?,
            output: decode_result(field(object, "output")?)?,
        }),
        _ => return Err(format!("unsupported recipe serializer {serializer}")),
    };

    match decoded {
        Decoded::Crafting(data) => {
            registry.register_or_replace_owned(Arc::new(Recipe::new(
                key,
                &vanilla_recipe_types::CRAFTING,
                data,
            )));
        }
        Decoded::Cooking(recipe_type, data) => {
            registry.register_or_replace_owned(Arc::new(Recipe::new(key, recipe_type, data)));
        }
        Decoded::Stonecutting(data) => {
            registry.register_or_replace_owned(Arc::new(Recipe::new(
                key,
                &vanilla_recipe_types::STONECUTTING,
                data,
            )));
        }
        Decoded::Smithing(data) => {
            registry.register_or_replace_owned(Arc::new(Recipe::new(
                key,
                &vanilla_recipe_types::SMITHING,
                data,
            )));
        }
        Decoded::Brewing(data) => {
            registry.register_or_replace_owned(Arc::new(Recipe::new(
                key,
                &vanilla_recipe_types::BREWING,
                data,
            )));
        }
    }
    Ok(())
}

fn decode_ingredient(
    value: &Value,
    resolve_tag: &mut impl FnMut(&Identifier) -> Option<Vec<ItemRef>>,
) -> Result<Ingredient, String> {
    match value {
        Value::String(raw) => {
            if let Some(tag) = raw.strip_prefix('#') {
                let tag = identifier(tag)?;
                let items =
                    resolve_tag(&tag).ok_or_else(|| format!("unknown required item tag #{tag}"))?;
                Ok(Ingredient::ResolvedTag {
                    tag,
                    items: Arc::from(items),
                })
            } else {
                let key = identifier(raw)?;
                let item = REGISTRY
                    .items
                    .by_key(&key)
                    .ok_or_else(|| format!("unknown recipe item {key}"))?;
                if item == &*crate::vanilla_items::AIR {
                    return Err("air is not a recipe ingredient".to_owned());
                }
                Ok(Ingredient::Item(item))
            }
        }
        Value::Array(choices) => {
            if choices.is_empty() {
                return Err("ingredient choice must not be empty".to_owned());
            }
            let mut items = Vec::with_capacity(choices.len());
            for choice in choices {
                let Value::String(raw) = choice else {
                    return Err("ingredient choice entries must be item identifiers".to_owned());
                };
                if raw.starts_with('#') {
                    return Err("an inline ingredient choice cannot contain a tag".to_owned());
                }
                let item = match decode_ingredient(choice, resolve_tag)? {
                    Ingredient::Item(item) => item,
                    _ => unreachable!("non-tag string decoded as an item"),
                };
                if !items.contains(&item) {
                    items.push(item);
                }
            }
            Ok(Ingredient::Choice(items.into_boxed_slice()))
        }
        _ => Err("ingredient must be an item, #tag, or inline item array".to_owned()),
    }
}

fn optional_ingredient(
    value: Option<&Value>,
    decode: &mut impl FnMut(&Value) -> Result<Ingredient, String>,
) -> Result<Option<Ingredient>, String> {
    value.map(decode).transpose()
}

fn decode_potion_ingredient(
    value: &Value,
    decode: &mut impl FnMut(&Value) -> Result<Ingredient, String>,
) -> Result<PotionIngredient, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "potion ingredient must be an object".to_owned())?;
    if object
        .keys()
        .any(|key| key != "item" && key != "potion_contents")
    {
        return Err("unknown potion ingredient field".to_owned());
    }
    let potions = object
        .get("potion_contents")
        .map(decode_potions_predicate)
        .transpose()?;
    Ok(PotionIngredient {
        ingredient: decode(field(object, "item")?)?,
        potions,
    })
}

fn decode_potions_predicate(value: &Value) -> Result<PotionsPredicate, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "potion_contents predicate must be an object".to_owned())?;
    if object.len() != 1 || !object.contains_key("potions") {
        return Err(
            "only PotionsPredicate.potions is supported by the typed brewing model".to_owned(),
        );
    }
    let potion = |raw: &str| {
        let key = identifier(raw)?;
        REGISTRY
            .potions
            .by_key(&key)
            .ok_or_else(|| format!("unknown potion {key}"))
    };
    match &object["potions"] {
        Value::String(raw) => {
            if let Some(tag) = raw.strip_prefix('#') {
                Ok(PotionsPredicate::Tag(identifier(tag)?))
            } else {
                Ok(PotionsPredicate::Single(potion(raw)?))
            }
        }
        Value::Array(holders) if !holders.is_empty() => {
            let potions = holders
                .iter()
                .map(|holder| {
                    let raw = holder
                        .as_str()
                        .filter(|raw| !raw.starts_with('#'))
                        .ok_or_else(|| "potion choice must contain direct potion ids".to_owned())?;
                    potion(raw)
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(PotionsPredicate::Choice(potions.into_boxed_slice()))
        }
        _ => Err("potions holder set must be an id, #tag, or non-empty id array".to_owned()),
    }
}

fn decode_result(value: &Value) -> Result<ItemStackTemplate, String> {
    crate::datapack::decode_item_stack_template(value)
}

fn decode_optional_result(value: &Value) -> Result<Option<ItemStackTemplate>, String> {
    if value.as_object().is_some_and(Map::is_empty) {
        Ok(None)
    } else {
        decode_result(value).map(Some)
    }
}

fn crafting_category(object: &Map<String, Value>) -> Result<RecipeBookCategoryKind, String> {
    let category = match optional_str(object, "category", "misc")? {
        "building" => CraftingBookCategory::Building,
        "redstone" => CraftingBookCategory::Redstone,
        "equipment" => CraftingBookCategory::Equipment,
        "misc" => CraftingBookCategory::Misc,
        other => return Err(format!("unknown crafting book category {other}")),
    };
    Ok(RecipeBookCategoryKind::Crafting(category))
}

fn cooking_category(object: &Map<String, Value>) -> Result<RecipeBookCategoryKind, String> {
    let category = match optional_str(object, "category", "misc")? {
        "food" => CookingBookCategory::Food,
        "blocks" => CookingBookCategory::Blocks,
        "misc" => CookingBookCategory::Misc,
        other => return Err(format!("unknown cooking book category {other}")),
    };
    Ok(RecipeBookCategoryKind::Cooking(category))
}

fn book_properties(
    object: &Map<String, Value>,
    category: RecipeBookCategoryKind,
) -> Result<RecipeProperties, String> {
    let group = match object.get("group") {
        Some(Value::String(group)) if !group.is_empty() => Some(group.clone()),
        Some(Value::String(_)) | None => None,
        Some(_) => return Err("recipe group must be a string".to_owned()),
    };
    Ok(RecipeProperties {
        special: false,
        placement: None,
        recipe_book: Some(RecipeBookProperties {
            category,
            group,
            show_notification: optional_bool(object, "show_notification", true)?,
        }),
    })
}

fn identifier(raw: &str) -> Result<Identifier, String> {
    Identifier::from_str(raw).map_err(|error| format!("invalid identifier {raw:?}: {error}"))
}

fn field<'a>(object: &'a Map<String, Value>, name: &str) -> Result<&'a Value, String> {
    object
        .get(name)
        .ok_or_else(|| format!("missing required recipe field {name}"))
}

fn string_field<'a>(object: &'a Map<String, Value>, name: &str) -> Result<&'a str, String> {
    field(object, name)?
        .as_str()
        .ok_or_else(|| format!("recipe field {name} must be a string"))
}

fn int_field(value: &Value, name: &str) -> Result<i32, String> {
    let number = value
        .get(name)
        .and_then(Value::as_i64)
        .ok_or_else(|| format!("recipe field {name} must be an integer"))?;
    i32::try_from(number).map_err(|_| format!("recipe field {name} is outside i32"))
}

fn usize_field(value: &Value, name: &str) -> Result<usize, String> {
    usize::try_from(int_field(value, name)?)
        .map_err(|_| format!("recipe field {name} must be >= 0"))
}

fn array_field<'a>(object: &'a Map<String, Value>, name: &str) -> Result<&'a [Value], String> {
    field(object, name)?
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| format!("recipe field {name} must be an array"))
}

fn object_field<'a>(
    object: &'a Map<String, Value>,
    name: &str,
) -> Result<&'a Map<String, Value>, String> {
    field(object, name)?
        .as_object()
        .ok_or_else(|| format!("recipe field {name} must be an object"))
}

fn optional_str<'a>(
    object: &'a Map<String, Value>,
    name: &str,
    default: &'a str,
) -> Result<&'a str, String> {
    match object.get(name) {
        Some(value) => value
            .as_str()
            .ok_or_else(|| format!("recipe field {name} must be a string")),
        None => Ok(default),
    }
}

fn optional_bool(object: &Map<String, Value>, name: &str, default: bool) -> Result<bool, String> {
    match object.get(name) {
        Some(value) => value
            .as_bool()
            .ok_or_else(|| format!("recipe field {name} must be a boolean")),
        None => Ok(default),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::item_stack::ItemStack;
    use crate::recipe::CraftingInput;
    use crate::recipe::registry::RecipeHandle;
    use crate::{TaggedRegistryExt as _, init_vanilla_registry, vanilla_items};

    #[test]
    fn owned_shaped_recipe_matches_and_drops_with_its_generation() {
        init_vanilla_registry();
        let mut registry = REGISTRY.recipes.prepare_overlay();
        load_data_pack_recipe(
            &mut registry,
            Identifier::new_static("test", "gold_stick"),
            &json!({
                "type": "minecraft:crafting_shapeless",
                "ingredients": ["minecraft:gold_ingot", "#minecraft:planks"],
                "result": {"id": "minecraft:stick", "count": 4}
            }),
            |tag| REGISTRY.items.get_tag(tag),
        )
        .expect("valid runtime recipe");
        registry.freeze(&REGISTRY.recipe_types);
        let weak = match registry
            .by_key(&Identifier::new_static("test", "gold_stick"))
            .expect("recipe inserted")
            .0
        {
            RecipeHandle::Shared(recipe) => Arc::downgrade(&recipe),
            RecipeHandle::Static(_) => panic!("runtime recipe must be shared"),
        };
        let input = CraftingInput::new(
            2,
            1,
            vec![
                ItemStack::new(&vanilla_items::GOLD_INGOT),
                ItemStack::new(&vanilla_items::OAK_PLANKS),
            ],
        );
        assert!(
            registry
                .find_match(&vanilla_recipe_types::CRAFTING, &input)
                .is_some()
        );
        drop(registry);
        assert!(weak.upgrade().is_none(), "reload generation must not leak");
    }
}
