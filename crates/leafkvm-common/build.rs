// SPDX-FileCopyrightText: 2026 LeafKVM Developers <i@kvm.rs>
// SPDX-License-Identifier: AGPL-3.0-only

use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Protocol codegen is behind the `proto` feature; without it this build
    // script is a no-op and `protoc` is not required.
    if std::env::var_os("CARGO_FEATURE_PROTO").is_none() {
        return Ok(());
    }

    let proto_dir = PathBuf::from("../../proto");
    let mut protos: Vec<PathBuf> = std::fs::read_dir(&proto_dir)?
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            path.extension()
                .is_some_and(|ext| ext == "proto")
                .then_some(path)
        })
        .collect();
    protos.sort();

    // The directory entry catches added/removed files, the file entries
    // catch edits.
    println!("cargo:rerun-if-changed={}", proto_dir.display());
    for proto in &protos {
        println!("cargo:rerun-if-changed={}", proto.display());
    }

    let out_dir = PathBuf::from(std::env::var("OUT_DIR")?);
    let descriptor_path = out_dir.join("descriptor.bin");
    prost_build::Config::new()
        // The protocol's open-ended oneofs: arms are added here every time
        // a subsystem grows a property, request or event, and no peer ever
        // handles all of them (an old client, a half-ported server, a GUI
        // that only cares about what it renders). `#[non_exhaustive]` makes
        // that contract explicit — every match outside this crate needs a
        // wildcard, so adding an arm can no longer break a consumer's
        // build. What the wildcard does is then a local decision: the
        // server answers "not implemented yet", the GUI
        // ignores what it doesn't render.
        //
        // The ClientMessage/ServerMessage envelopes stay exhaustive on
        // purpose: they have a handful of arms, change once a year, and a
        // new one is a genuinely new message shape that every transport
        // must be forced to handle.
        .type_attribute(".leafkvm.Property.prop", "#[non_exhaustive]")
        .type_attribute(".leafkvm.Request.req", "#[non_exhaustive]")
        .type_attribute(".leafkvm.Response.resp", "#[non_exhaustive]")
        .type_attribute(".leafkvm.Event.event", "#[non_exhaustive]")
        .file_descriptor_set_path(&descriptor_path)
        .compile_protos(&protos, &[proto_dir])?;

    // ProtoJSON serde impls. Proto field names (snake_case) are preserved
    // because this JSON's main consumer is the on-disk config, which is
    // read and edited by humans; unknown fields are ignored so a firmware
    // downgrade can still parse a newer config.
    pbjson_build::Builder::new()
        .register_descriptors(&std::fs::read(&descriptor_path)?)?
        .preserve_proto_field_names()
        .ignore_unknown_fields()
        .build(&[".leafkvm"])?;

    generate_lookups(&descriptor_path, &out_dir.join("leafkvm.numbers.rs"))?;

    Ok(())
}

/// Generate, from the descriptor set, so nothing is hand-copied out of
/// proto.proto:
/// - `property::Prop::number()`, mapping each `Property.prop` arm to its
///   field number, and `number_of` / `name_of` between the arm's proto name
///   and that number;
/// - the `(leafkvm.tier)` option of every arm: `Prop::tier_of(number)`
///   (needed before a value exists), `Prop::tier()`, `event::Event::tier()`
///   and `request::Req::tier()`.
///
/// The tier matches are generated inside this crate, where the oneof enums
/// are still exhaustive, and an arm without an explicit `tier` option fails
/// the build: there is no default tier.
fn generate_lookups(
    descriptor_path: &std::path::Path,
    out_path: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    // prost-reflect rather than prost-types: the latter drops extension
    // options such as `(leafkvm.tier)`.
    let pool = prost_reflect::DescriptorPool::decode(&*std::fs::read(descriptor_path)?)?;
    let tier_option = pool
        .get_extension_by_name("leafkvm.tier")
        .ok_or("leafkvm.tier option not found in descriptor set")?;
    let tier_enum = pool
        .get_enum_by_name("leafkvm.Tier")
        .ok_or("leafkvm.Tier enum not found in descriptor set")?;

    // (arm name, field number, tier variant) of every arm of one oneof.
    let arms = |message: &str, oneof: &str| -> Result<Vec<(String, u32, String)>, String> {
        let message = pool
            .get_message_by_name(message)
            .ok_or(format!("{message} not found in descriptor set"))?;
        let oneof = message
            .oneofs()
            .find(|o| o.name() == oneof)
            .ok_or(format!("{} has no oneof {oneof}", message.full_name()))?;
        oneof
            .fields()
            .map(|field| {
                let options = field.options();
                if !options.has_extension(&tier_option) {
                    return Err(format!(
                        "{} has no (leafkvm.tier) option; every arm needs one",
                        field.full_name()
                    ));
                }
                let number = options
                    .get_extension(&tier_option)
                    .as_enum_number()
                    .ok_or("(leafkvm.tier) is not an enum value")?;
                let value = tier_enum
                    .get_value(number)
                    .ok_or(format!("{}: unknown tier {number}", field.full_name()))?;
                // TIER_READ_ONLY -> ReadOnly, as prost strips the prefix.
                let variant = value.name().strip_prefix("TIER_").unwrap_or(value.name());
                Ok((
                    field.name().to_owned(),
                    field.number(),
                    upper_camel(&variant.to_ascii_lowercase()),
                ))
            })
            .collect()
    };
    let props = arms("leafkvm.Property", "prop")?;
    let events = arms("leafkvm.Event", "event")?;
    let reqs = arms("leafkvm.Request", "req")?;

    // The boolean `(leafkvm.read_only)` and `(leafkvm.lazy)` options of every
    // `Property.prop` arm, as (field number, option set) pairs; absent = false.
    let property_flag = |option: &str| -> Result<Vec<(u32, bool)>, String> {
        let extension = pool
            .get_extension_by_name(option)
            .ok_or(format!("{option} option not found in descriptor set"))?;
        let message = pool
            .get_message_by_name("leafkvm.Property")
            .ok_or("leafkvm.Property not found in descriptor set")?;
        let oneof = message
            .oneofs()
            .find(|o| o.name() == "prop")
            .ok_or("leafkvm.Property has no oneof prop")?;
        oneof
            .fields()
            .map(|field| {
                let options = field.options();
                let set = options.has_extension(&extension)
                    && options
                        .get_extension(&extension)
                        .as_bool()
                        .ok_or(format!("{option} is not a bool"))?;
                Ok((field.number(), set))
            })
            .collect()
    };
    let read_only = property_flag("leafkvm.read_only")?;
    let lazy = property_flag("leafkvm.lazy")?;

    let mut out = String::from(
        "impl property::Prop {\n\
         \x20   /// Field number of this variant in `Property.prop`.\n\
         \x20   pub fn number(&self) -> u32 {\n\
         \x20       match self {\n",
    );
    for (name, number, _) in &props {
        out.push_str(&format!(
            "            property::Prop::{}(_) => {number},\n",
            upper_camel(name)
        ));
    }
    out.push_str(
        "        }\n    }\n\n\
         \x20   /// Field number of the `Property.prop` arm with this proto\n\
         \x20   /// (snake_case) name.\n\
         \x20   pub fn number_of(name: &str) -> Option<u32> {\n\
         \x20       match name {\n",
    );
    for (name, number, _) in &props {
        out.push_str(&format!("            {name:?} => Some({number}),\n"));
    }
    out.push_str(
        "            _ => None,\n        }\n    }\n\n\
         \x20   /// Proto (snake_case) name of the `Property.prop` arm with this\n\
         \x20   /// field number.\n\
         \x20   pub fn name_of(number: u32) -> Option<&'static str> {\n\
         \x20       match number {\n",
    );
    for (name, number, _) in &props {
        out.push_str(&format!("            {number} => Some({name:?}),\n"));
    }
    out.push_str(
        "            _ => None,\n        }\n    }\n\n\
         \x20   /// Minimum tier that receives the `Property.prop` arm with this\n\
         \x20   /// field number (`(leafkvm.tier)`).\n\
         \x20   pub fn tier_of(number: u32) -> Option<Tier> {\n\
         \x20       match number {\n",
    );
    for (_, number, tier) in &props {
        out.push_str(&format!("            {number} => Some(Tier::{tier}),\n"));
    }
    out.push_str("            _ => None,\n        }\n    }\n\n");
    for (fn_name, doc, flags) in [
        (
            "read_only_of",
            "Whether the `Property.prop` arm with this field number is\n\
             \x20   /// server-owned (`(leafkvm.read_only)`): `set_property` rejects it.",
            &read_only,
        ),
        (
            "lazy_of",
            "Whether the `Property.prop` arm with this field number is\n\
             \x20   /// fetched on demand only (`(leafkvm.lazy)`): never pushed unasked.",
            &lazy,
        ),
    ] {
        out.push_str(&format!(
            "    /// {doc}\n\
             \x20   pub fn {fn_name}(number: u32) -> Option<bool> {{\n\
             \x20       match number {{\n"
        ));
        for (number, set) in flags.iter() {
            out.push_str(&format!("            {number} => Some({set}),\n"));
        }
        out.push_str("            _ => None,\n        }\n    }\n\n");
    }
    out.push_str(
        "    /// Minimum tier that receives this property (`(leafkvm.tier)`).\n\
         \x20   pub fn tier(&self) -> Tier {\n\
         \x20       match self {\n",
    );
    for (name, _, tier) in &props {
        out.push_str(&format!(
            "            property::Prop::{}(_) => Tier::{tier},\n",
            upper_camel(name)
        ));
    }
    out.push_str("        }\n    }\n}\n");

    for (enum_path, doc, arms) in [
        ("event::Event", "receives this event", &events),
        ("request::Req", "may send this request", &reqs),
    ] {
        out.push_str(&format!(
            "\nimpl {enum_path} {{\n\
             \x20   /// Minimum tier that {doc} (`(leafkvm.tier)`).\n\
             \x20   pub fn tier(&self) -> Tier {{\n\
             \x20       match self {{\n"
        ));
        for (name, _, tier) in arms.iter() {
            out.push_str(&format!(
                "            {enum_path}::{}(_) => Tier::{tier},\n",
                upper_camel(name)
            ));
        }
        out.push_str("        }\n    }\n}\n");
    }
    std::fs::write(out_path, out)?;
    Ok(())
}

/// snake_case -> UpperCamelCase, matching prost's variant naming for the
/// simple identifiers used in the protocol's oneofs.
fn upper_camel(name: &str) -> String {
    name.split('_')
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect()
}
