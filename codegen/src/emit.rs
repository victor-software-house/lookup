//! Transforms `progeny`'s emitted ASTs (`syn 3` + `prettyplease`) and renders
//! every generated file through Askama `.rs.j2` templates.

use std::collections::BTreeMap;

use askama::Template;
use camino::{Utf8Path, Utf8PathBuf};
use quote::ToTokens;
use syn::{
    Attribute, File, ImplItem, Item, ItemImpl, Type, Visibility, parse_quote,
    visit_mut::{self, VisitMut},
};

use crate::CodegenError;

#[derive(Template)]
#[template(path = "support_mod.rs.j2", escape = "none")]
struct SupportModTemplate<'a> {
    body: &'a str,
}

#[derive(Template)]
#[template(path = "generated_mod.rs.j2", escape = "none")]
struct GeneratedModTemplate<'a> {
    spec_path: &'a str,
    provider_name: &'a str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeylessSupport {
    Disallowed,
    Allowed,
}

#[derive(Template)]
#[template(path = "client_mod.rs.j2", escape = "none")]
struct ClientModTemplate<'a> {
    body: &'a str,
    auth_method: &'a str,
    allow_keyless: bool,
}

#[derive(Template)]
#[template(path = "module_file.rs.j2", escape = "none")]
struct ModuleFileTemplate<'a> {
    body: &'a str,
}

/// Renders the single shared `crates/api-auth/src/support.rs` module.
pub(crate) fn render_support_module(raw_support: &str) -> Result<String, CodegenError> {
    let mut parsed = parse_rust("support.rs", raw_support)?;
    strip_allow_attrs(&mut parsed);
    strip_client_feature_cfgs(&mut parsed);
    promote_pub_crate(&mut parsed);
    let formatted = prettyplease::unparse(&parsed);
    SupportModTemplate {
        body: formatted.trim(),
    }
    .render()
    .map_err(|err| CodegenError::Template(err.to_string()))
}

/// Emits the split module tree (`generated.rs`, `generated/client.rs`,
/// `generated/operations.rs`, `generated/types.rs`) for one provider crate.
pub(crate) fn emit_provider_files(
    progeny_files: &BTreeMap<Utf8PathBuf, String>,
    provider_name: &str,
    spec_path: &str,
    auth_method: &str,
    keyless: KeylessSupport,
) -> Result<BTreeMap<String, String>, CodegenError> {
    let client_src = require_progeny_file(progeny_files, "src/client.rs")?;
    let operations_src = require_progeny_file(progeny_files, "src/operations.rs")?;
    let types_src = require_progeny_file(progeny_files, "src/types.rs")?;

    let mut client_file = parse_rust("client.rs", client_src)?;
    let mut operations_file = parse_rust("operations.rs", operations_src)?;
    let mut types_file = parse_rust("types.rs", types_src)?;

    for ast in [&mut client_file, &mut operations_file, &mut types_file] {
        strip_allow_attrs(ast);
    }
    harden_client_constructors(&mut client_file, provider_name, auth_method)?;

    let mut rendered = BTreeMap::new();
    let generated_mod = GeneratedModTemplate {
        spec_path,
        provider_name,
    }
    .render()
    .map_err(|err| CodegenError::Template(err.to_string()))?;
    rendered.insert("generated.rs".to_owned(), generated_mod);

    let client_body = prettyplease::unparse(&client_file);
    let client_mod = ClientModTemplate {
        body: client_body.trim(),
        auth_method,
        allow_keyless: keyless == KeylessSupport::Allowed,
    }
    .render()
    .map_err(|err| CodegenError::Template(err.to_string()))?;
    rendered.insert("generated/client.rs".to_owned(), client_mod);

    rendered.insert(
        "generated/operations.rs".to_owned(),
        render_plain_module(&operations_file)?,
    );
    rendered.insert(
        "generated/types.rs".to_owned(),
        render_plain_module(&types_file)?,
    );

    Ok(rendered)
}

pub(crate) fn require_progeny_file<'a>(
    files: &'a BTreeMap<Utf8PathBuf, String>,
    key: &str,
) -> Result<&'a str, CodegenError> {
    files
        .get(Utf8Path::new(key))
        .map(String::as_str)
        .ok_or_else(|| CodegenError::MissingProgenyFile {
            file: key.to_owned(),
        })
}

fn render_plain_module(ast: &File) -> Result<String, CodegenError> {
    let formatted = prettyplease::unparse(ast);
    ModuleFileTemplate {
        body: formatted.trim(),
    }
    .render()
    .map_err(|err| CodegenError::Template(err.to_string()))
}

fn parse_rust(label: &str, source: &str) -> Result<File, CodegenError> {
    syn::parse_file(source).map_err(|source| CodegenError::ParseRust {
        label: label.to_owned(),
        source,
    })
}

fn strip_allow_attrs(ast: &mut File) {
    struct AllowStripper;

    impl VisitMut for AllowStripper {
        fn visit_attributes_mut(&mut self, attrs: &mut Vec<Attribute>) {
            attrs.retain(|attr| !attr.path().is_ident("allow"));
            for attr in attrs {
                visit_mut::visit_attribute_mut(self, attr);
            }
        }
    }

    ast.attrs.retain(|attr| !attr.path().is_ident("allow"));
    AllowStripper.visit_file_mut(ast);
}

fn strip_client_feature_cfgs(ast: &mut File) {
    struct ClientCfgStripper;

    impl VisitMut for ClientCfgStripper {
        fn visit_attributes_mut(&mut self, attrs: &mut Vec<Attribute>) {
            attrs.retain(|attr| {
                if !attr.path().is_ident("cfg") {
                    return true;
                }
                let rendered = ToTokens::to_token_stream(attr).to_string();
                !rendered.contains(r#""client""#)
            });
            for attr in attrs {
                visit_mut::visit_attribute_mut(self, attr);
            }
        }
    }

    ClientCfgStripper.visit_file_mut(ast);
}

/// Promotes `pub(crate)` items inside the shared `lookup_api_auth::support`
/// module to `pub` so sibling provider crates can call `support` helpers while
/// the module itself stays `#[doc(hidden)]`.
fn promote_pub_crate(ast: &mut File) {
    struct PubCratePromoter;

    impl VisitMut for PubCratePromoter {
        fn visit_visibility_mut(&mut self, vis: &mut Visibility) {
            if matches!(vis, Visibility::Restricted(_)) {
                *vis = parse_quote!(pub);
            }
            visit_mut::visit_visibility_mut(self, vis);
        }
    }

    PubCratePromoter.visit_file_mut(ast);
}

/// Removes unauthenticated/redirect-following `Client::new` and
/// `impl Default for Client`, demotes `Client::with_client` and raw credential
/// setters to private visibility, and verifies `auth_method` is present on
/// `Client`.
fn harden_client_constructors(
    client_file: &mut File,
    provider_name: &str,
    auth_method: &str,
) -> Result<(), CodegenError> {
    let mut removed_new = false;
    let mut saw_auth_method = false;

    client_file.items.retain_mut(|top_item| match top_item {
        Item::Impl(impl_block) if is_default_impl_for_client(impl_block) => false,
        Item::Impl(impl_block) if is_inherent_impl_for_client(impl_block) => {
            impl_block.items.retain_mut(|member| match member {
                ImplItem::Fn(func) => {
                    let name = func.sig.ident.to_string();
                    if name == "new" {
                        removed_new = true;
                        return false;
                    }
                    if name == auth_method {
                        saw_auth_method = true;
                        func.vis = Visibility::Inherited;
                    } else if name == "with_client" || name.starts_with("with_") {
                        func.vis = Visibility::Inherited;
                    }
                    true
                }
                _ => true,
            });
            true
        }
        _ => true,
    });

    if !removed_new {
        return Err(CodegenError::MissingClientNew {
            provider: provider_name.to_owned(),
        });
    }
    if !saw_auth_method {
        return Err(CodegenError::MissingAuthMethod {
            provider: provider_name.to_owned(),
            method: auth_method.to_owned(),
        });
    }
    Ok(())
}

fn is_inherent_impl_for_client(impl_block: &ItemImpl) -> bool {
    impl_block.trait_.is_none() && impl_target_is(impl_block, "Client")
}

fn is_default_impl_for_client(impl_block: &ItemImpl) -> bool {
    let Some((trait_path, _)) = &impl_block.trait_ else {
        return false;
    };
    let is_default = trait_path
        .segments
        .last()
        .is_some_and(|seg| seg.ident == "Default");
    is_default && impl_target_is(impl_block, "Client")
}

fn impl_target_is(impl_block: &ItemImpl, expected: &str) -> bool {
    match &*impl_block.self_ty {
        Type::Path(type_path) => type_path
            .path
            .segments
            .last()
            .is_some_and(|seg| seg.ident == expected),
        _ => false,
    }
}

#[cfg(test)]
mod tests;
