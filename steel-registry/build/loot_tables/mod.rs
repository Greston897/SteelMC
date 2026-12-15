//! Build script for generating vanilla loot table definitions.

use std::{fs, path::Path, str::FromStr};

use heck::{ToShoutySnakeCase, ToSnakeCase};
use proc_macro2::{Ident, Span, TokenStream};
use quote::quote;
use steel_utils::Identifier;

mod conditions;
mod entries;
mod functions;
mod values;

#[path = "../../src/loot_table/datapack_json.rs"]
mod datapack_json;
pub(super) use datapack_json::*;

use conditions::generate_condition;
use entries::generate_pool;
use functions::generate_function;
use values::{
    generate_damage_source_predicate, generate_enchantment_options, generate_entity_predicate,
    generate_instrument_options, generate_location_predicate, generate_loot_context_entity,
    generate_loot_type, generate_number_provider, generate_tool_predicate,
};

struct LootTableData {
    /// Full key path like "`blocks/acacia_button`"
    key: String,
    /// Rust identifier like "`BLOCKS_ACACIA_BUTTON`"
    const_ident: Ident,
    /// The loot type as a `TokenStream`
    loot_type: TokenStream,
    /// Generated pools
    pools: Vec<TokenStream>,
    /// Table-level functions
    functions: Vec<TokenStream>,
    /// Random sequence identifier
    random_sequence: Option<String>,
}

pub(crate) fn build() -> TokenStream {
    let loot_table_dir = "../steel-utils/build_assets/builtin_datapacks/minecraft/loot_table";
    println!("cargo:rerun-if-changed={loot_table_dir}");
    let mut tables: Vec<LootTableData> = Vec::new();

    // Recursively read all loot table JSON files
    fn read_loot_tables(dir: &Path, base_dir: &Path, tables: &mut Vec<LootTableData>) {
        let entries = match fs::read_dir(dir) {
            Ok(e) => e,
            Err(_) => return,
        };

        for entry in entries.flatten() {
            let path = entry.path();

            if path.is_dir() {
                read_loot_tables(&path, base_dir, tables);
            } else if path.extension().and_then(|s| s.to_str()) == Some("json") {
                let relative_path = path
                    .strip_prefix(base_dir)
                    .unwrap_or(&path)
                    .with_extension("");
                let key = relative_path
                    .to_str()
                    .unwrap_or("unknown")
                    .replace('\\', "/");

                let content = match fs::read_to_string(&path) {
                    Ok(c) => c,
                    Err(_) => continue,
                };

                let loot_table: LootTableJson = match serde_json::from_str(&content) {
                    Ok(t) => t,
                    Err(e) => {
                        panic!("Failed to parse loot table {key}: {e}");
                    }
                };

                // Generate const identifier from the key
                let const_name = key.replace('/', "_").to_shouty_snake_case();
                let const_ident = Ident::new(&const_name, Span::call_site());

                let pools: Vec<TokenStream> = loot_table.pools.iter().map(generate_pool).collect();
                let functions: Vec<TokenStream> = loot_table
                    .modifier
                    .as_ref()
                    .map_or_default(ModifierJson::functions)
                    .into_iter()
                    .map(generate_function)
                    .collect();

                let random_sequence = loot_table
                    .random_sequence
                    .as_ref()
                    .map(|s| s.strip_prefix("minecraft:").unwrap_or(s).to_string());

                tables.push(LootTableData {
                    key,
                    const_ident,
                    loot_type: generate_loot_type(
                        loot_table.loot_type.as_deref().unwrap_or("minecraft:empty"),
                    ),
                    pools,
                    functions,
                    random_sequence,
                });
            }
        }
    }

    read_loot_tables(
        Path::new(loot_table_dir),
        Path::new(loot_table_dir),
        &mut tables,
    );

    let mut stream = TokenStream::new();

    // Imports
    stream.extend(quote! {
    use steel_utils::Identifier;
    use crate::loot_table::{
        BlockPredicate, BonusFormula, ConditionalLootFunction, CopySource, DamageSourcePredicate,
        DamageTagPredicate, DyeColor, EnchantedChance, EnchantmentOptions, EntityEquipment,
        EntityFlags, EntityPredicate, EquipmentSlotGroup, InstrumentOptions, ItemPredicate,
        LocationPredicate, LootCondition, LootContextEntity, LootEntry, LootFunction, LootPool,
        LootTable, LootTableRef, LootTableRegistry, LootType, NameTarget, NumberProvider,
        PropertyCheck, StewEffect, ToolPredicate,
    };
        });

    // Generate static constants for each loot table
    for table in &tables {
        let const_ident = &table.const_ident;
        let key = &table.key;
        let loot_type = &table.loot_type;
        let pools = &table.pools;
        let functions = &table.functions;

        let random_sequence = if let Some(seq) = &table.random_sequence {
            quote! { Some(Identifier::vanilla_static(#seq)) }
        } else {
            quote! { None }
        };

        stream.extend(quote! {
            pub static #const_ident: LootTable = LootTable {
                key: Identifier::vanilla_static(#key),
                loot_type: #loot_type,
                pools: std::borrow::Cow::Borrowed(&[#(#pools),*]),
                functions: std::borrow::Cow::Borrowed(&[#(#functions),*]),
                random_sequence: #random_sequence,
            };
        });
    }

    // Generate registration function
    let register_calls: Vec<TokenStream> = tables
        .iter()
        .map(|t| {
            let const_ident = &t.const_ident;
            quote! { registry.register(&#const_ident); }
        })
        .collect();

    stream.extend(quote! {
        pub fn register_loot_tables(registry: &mut LootTableRegistry) {
            #(#register_calls)*
        }
    });

    // Generate a struct with categorized access for convenience
    // Group tables by their top-level directory
    let mut categories: std::collections::BTreeMap<String, Vec<(&LootTableData, Ident)>> =
        std::collections::BTreeMap::new();

    for table in &tables {
        let category = table.key.split('/').next().unwrap_or("other").to_string();
        let field_name = table
            .key
            .split('/')
            .skip(1)
            .collect::<Vec<_>>()
            .join("_")
            .to_snake_case();
        let field_name = if field_name.is_empty() {
            table.key.to_snake_case()
        } else {
            field_name
        };
        let field_ident = Ident::new(&field_name, Span::call_site());
        categories
            .entry(category)
            .or_default()
            .push((table, field_ident));
    }

    // Generate category structs
    for (category, items) in &categories {
        let struct_name = Ident::new(
            &format!(
                "{}LootTables",
                category
                    .to_snake_case()
                    .replace('_', " ")
                    .split_whitespace()
                    .map(|s| {
                        let mut c = s.chars();
                        match c.next() {
                            None => String::new(),
                            Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                        }
                    })
                    .collect::<String>()
            ),
            Span::call_site(),
        );

        let fields: Vec<TokenStream> = items
            .iter()
            .map(|(_, field_ident)| {
                quote! { pub #field_ident: LootTableRef, }
            })
            .collect();

        let inits: Vec<TokenStream> = items
            .iter()
            .map(|(table, field_ident)| {
                let const_ident = &table.const_ident;
                quote! { #field_ident: &#const_ident, }
            })
            .collect();

        stream.extend(quote! {
            pub struct #struct_name {
                #(#fields)*
            }

            impl #struct_name {
                pub const fn new() -> Self {
                    Self {
                        #(#inits)*
                    }
                }
            }
        });
    }

    // Generate the main LOOT_TABLES struct
    let category_fields: Vec<TokenStream> = categories
        .keys()
        .map(|category| {
            let field_ident = Ident::new(&category.to_snake_case(), Span::call_site());
            let struct_name = Ident::new(
                &format!(
                    "{}LootTables",
                    category
                        .to_snake_case()
                        .replace('_', " ")
                        .split_whitespace()
                        .map(|s| {
                            let mut c = s.chars();
                            match c.next() {
                                None => String::new(),
                                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                            }
                        })
                        .collect::<String>()
                ),
                Span::call_site(),
            );
            quote! { pub #field_ident: #struct_name, }
        })
        .collect();

    let category_inits: Vec<TokenStream> = categories
        .keys()
        .map(|category| {
            let field_ident = Ident::new(&category.to_snake_case(), Span::call_site());
            let struct_name = Ident::new(
                &format!(
                    "{}LootTables",
                    category
                        .to_snake_case()
                        .replace('_', " ")
                        .split_whitespace()
                        .map(|s| {
                            let mut c = s.chars();
                            match c.next() {
                                None => String::new(),
                                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                            }
                        })
                        .collect::<String>()
                ),
                Span::call_site(),
            );
            quote! { #field_ident: #struct_name::new(), }
        })
        .collect();

    // Keep the compiled forms of vanilla predicates addressable to runtime
    // loot tables. Non-loot predicate schemas (for example block transformer
    // holder sets) belong to their own registries and are intentionally skipped.
    fn loot_predicates(dir: &Path, root: &Path, out: &mut Vec<(String, TokenStream)>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                loot_predicates(&path, root, out);
            } else if path.extension().and_then(|extension| extension.to_str()) == Some("json") {
                let Ok(source) = fs::read_to_string(&path) else {
                    continue;
                };
                let Ok(json) = serde_json::from_str::<LootConditionJson>(&source) else {
                    continue;
                };
                let name = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .with_extension("")
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((name, conditions::generate_condition_object(&json)));
            }
        }
    }
    let mut predicates = Vec::new();
    let predicate_dir =
        Path::new("../steel-utils/build_assets/builtin_datapacks/minecraft/predicate");
    loot_predicates(predicate_dir, predicate_dir, &mut predicates);
    predicates.sort_by(|left, right| left.0.cmp(&right.0));
    let predicate_statics: Vec<Ident> = predicates
        .iter()
        .map(|(name, _)| {
            Ident::new(
                &format!("PREDICATE_{}", name.to_shouty_snake_case()),
                Span::call_site(),
            )
        })
        .collect();
    for ((name, condition), ident) in predicates.iter().zip(&predicate_statics) {
        stream.extend(quote! {
            static #ident: std::sync::LazyLock<LootCondition> =
                std::sync::LazyLock::new(|| #condition);
        });
        let _ = name;
    }
    let predicate_arms = predicates
        .iter()
        .zip(&predicate_statics)
        .map(|((name, _), ident)| {
            quote! { #name => Some(&*#ident), }
        });
    stream.extend(quote! {
        /// Resolves a compiled vanilla loot predicate for runtime table decoding.
        pub fn predicate_by_key(key: &Identifier) -> Option<&'static LootCondition> {
            if key.namespace.as_ref() != "minecraft" {
                return None;
            }
            match key.path.as_ref() {
                #(#predicate_arms)*
                _ => None,
            }
        }
    });

    stream.extend(quote! {
        pub struct LootTables {
            #(#category_fields)*
        }

        impl LootTables {
            pub const fn new() -> Self {
                Self {
                    #(#category_inits)*
                }
            }
        }

        pub static LOOT_TABLES: LootTables = LootTables::new();
    });

    stream
}
