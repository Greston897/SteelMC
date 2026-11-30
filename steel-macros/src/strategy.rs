/// Represents a parsed strategy from read/write attributes.
///
/// Supports:
/// - Simple: `VarInt`, `Byte`, `Json`
/// - Container: `Prefixed(VarInt)`, `Prefixed(VarInt, inner = VarInt)`
/// - Unprefixed: `Unprefixed`, `Unprefixed(inner = VarInt)`
#[derive(Clone)]
pub(super) struct Strategy {
    pub(super) name: Ident,
    /// For Prefixed: the prefix type (e.g., `VarInt`, u16)
    pub(super) prefix_type: Option<syn::Type>,
    /// For container strategies: how to read/write inner elements
    pub(super) inner: Option<Box<Strategy>>,
}

impl Strategy {
    pub(super) fn name_str(&self) -> String {
        self.name.to_string()
    }

    /// Gets the prefix type as a token stream, expanding known identifiers to full paths.
    pub(super) fn prefix_type_tokens(&self) -> Option<TokenStream> {
        self.prefix_type.as_ref().map(expand_known_type)
    }
}

/// Expands known type identifiers to their fully qualified paths.
///
/// For example, `VarInt` becomes `steel_utils::codec::VarInt`.
pub(super) fn expand_known_type(ty: &syn::Type) -> TokenStream {
    // Check if it's a simple path (single identifier)
    if let syn::Type::Path(type_path) = ty
        && type_path.qself.is_none()
        && type_path.path.segments.len() == 1
    {
        let segment = &type_path.path.segments[0];
        if segment.arguments.is_empty() {
            let ident_str = segment.ident.to_string();
            // Expand known codec types
            match ident_str.as_str() {
                "VarInt" => return quote! { steel_utils::codec::VarInt },
                "VarLong" => return quote! { steel_utils::codec::VarLong },
                _ => {}
            }
        }
    }
    // For unknown types, use as-is
    quote! { #ty }
}

impl Parse for Strategy {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let name: Ident = input.parse()?;

        let mut prefix_type = None;
        let mut inner = None;

        // Check for parentheses with arguments
        if input.peek(Paren) {
            let content;
            syn::parenthesized!(content in input);

            if !content.is_empty() {
                // Check if first token is "inner" (for Unprefixed(inner = ...))
                let is_inner_first = {
                    let fork = content.fork();
                    if let Ok(ident) = fork.parse::<Ident>() {
                        ident == "inner" && fork.peek(syn::Token![=])
                    } else {
                        false
                    }
                };

                if is_inner_first {
                    // Parse: inner = Strategy
                    content.parse::<Ident>()?; // consume "inner"
                    content.parse::<syn::Token![=]>()?;
                    inner = Some(Box::new(content.parse()?));
                } else {
                    // First argument is prefix type
                    prefix_type = Some(content.parse()?);

                    // Check for ", inner = ..."
                    if content.peek(syn::Token![,]) {
                        content.parse::<syn::Token![,]>()?;

                        if !content.is_empty() {
                            let inner_kw: Ident = content.parse()?;
                            if inner_kw != "inner" {
                                return Err(syn::Error::new(inner_kw.span(), "expected `inner`"));
                            }
                            content.parse::<syn::Token![=]>()?;
                            inner = Some(Box::new(content.parse()?));
                        }
                    }
                }
            }
        }

        Ok(Strategy {
            name,
            prefix_type,
            inner,
        })
    }
}
use proc_macro2::TokenStream;
use quote::quote;
use syn::{
    Ident,
    parse::{Parse, ParseStream},
    token::Paren,
};

pub(super) const ALLOWED_TYPES: [&str; 12] = [
    "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64", "u128", "usize",
];

#[cfg(test)]
mod tests {
    use super::{ALLOWED_TYPES, Strategy, expand_known_type};

    #[test]
    fn parses_simple_strategy() {
        let strategy: Strategy = syn::parse_str("VarInt").expect("VarInt parses");
        assert_eq!(strategy.name_str(), "VarInt");
        assert!(strategy.prefix_type.is_none());
        assert!(strategy.inner.is_none());
    }

    #[test]
    fn parses_prefixed_strategy_and_expands_varint() {
        let strategy: Strategy =
            syn::parse_str("Prefixed(VarInt)").expect("Prefixed(VarInt) parses");
        assert_eq!(strategy.name_str(), "Prefixed");
        let prefix = strategy
            .prefix_type_tokens()
            .expect("prefix type present")
            .to_string();
        assert_eq!(prefix, "steel_utils :: codec :: VarInt");
        assert!(strategy.inner.is_none());
    }

    #[test]
    fn parses_prefixed_strategy_with_inner_strategy() {
        let strategy: Strategy =
            syn::parse_str("Prefixed(u16, inner = VarLong)").expect("Prefixed with inner parses");
        assert_eq!(strategy.name_str(), "Prefixed");
        assert_eq!(
            strategy
                .prefix_type_tokens()
                .expect("prefix present")
                .to_string(),
            "u16"
        );
        let inner = strategy.inner.expect("inner strategy present");
        assert_eq!(inner.name_str(), "VarLong");
    }

    #[test]
    fn parses_unprefixed_with_and_without_inner() {
        let bare: Strategy = syn::parse_str("Unprefixed").expect("bare Unprefixed parses");
        assert_eq!(bare.name_str(), "Unprefixed");
        assert!(bare.prefix_type.is_none());
        assert!(bare.inner.is_none());

        let with_inner: Strategy = syn::parse_str("Unprefixed(inner = Prefixed(VarInt))")
            .expect("Unprefixed(inner = ...) parses");
        assert_eq!(with_inner.name_str(), "Unprefixed");
        assert!(with_inner.prefix_type.is_none());
        let inner = with_inner.inner.expect("inner present");
        assert_eq!(inner.name_str(), "Prefixed");
        assert_eq!(
            inner
                .prefix_type_tokens()
                .expect("nested prefix present")
                .to_string(),
            "steel_utils :: codec :: VarInt"
        );
    }

    #[test]
    fn rejects_unknown_named_argument_in_prefixed() {
        let err = syn::parse_str::<Strategy>("Prefixed(VarInt, bogus = Byte)")
            .err()
            .expect("unknown keyword must fail");
        assert!(err.to_string().contains("expected `inner`"));
    }

    #[test]
    fn expand_known_type_preserves_custom_and_qualified_paths() {
        let var_int: syn::Type = syn::parse_str("VarInt").expect("type parses");
        assert_eq!(
            expand_known_type(&var_int).to_string(),
            "steel_utils :: codec :: VarInt"
        );

        let var_long: syn::Type = syn::parse_str("VarLong").expect("type parses");
        assert_eq!(
            expand_known_type(&var_long).to_string(),
            "steel_utils :: codec :: VarLong"
        );

        let qualified: syn::Type = syn::parse_str("my_mod::VarInt").expect("qualified type parses");
        assert_eq!(
            expand_known_type(&qualified).to_string(),
            "my_mod :: VarInt"
        );

        let primitive: syn::Type = syn::parse_str("u32").expect("primitive type parses");
        assert_eq!(expand_known_type(&primitive).to_string(), "u32");
        assert!(ALLOWED_TYPES.contains(&"u32"));
    }
}
