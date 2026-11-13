//! The mutating verbs: `create_*`, `delete_component`, `rename_component`,
//! the `set_*` property edits, and their value/name validators. Every edit is
//! a pure `&str -> Result<String, EditError>` built on [`crate::xml`]'s
//! locate-and-splice primitives.

use crate::query::{available_rates, resolve_trigger};
use crate::xml::*;
use crate::{EditError, SECURITY_LEVELS, STORAGE_TYPES};

/// A backing-script file the CLI should rename on disk after [`rename_component`].
/// `old`/`new` are paths relative to the project's `Scripts/` directory (exactly
/// the `.m1scr` files M1-Build renames when you rename a script in its UI).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptRename {
    pub old: String,
    pub new: String,
}

/// Shared insert primitive: place a new `<Component>` as the last *direct* child
/// of `name`'s parent group (at the parent's indentation), then mirror it into the
/// `<Organisation>` view tree. `attrs` are extra attributes emitted right after
/// `Classname` (e.g. ` Filename="…"`); `body(indent)` is the element's inner
/// content — `None` makes the element self-closing, `Some(s)` wraps it as
/// `<Component …>{s}\n{indent}</Component>` (so `s` must carry its own leading
/// `\n{indent} …`). This is exactly how M1-Build itself serialises an insert.
fn insert_component(
    xml: &str,
    name: &str,
    classname: &str,
    attrs: &str,
    body: impl FnOnce(&str) -> Option<String>,
) -> Result<String, EditError> {
    if exists(xml, name)? {
        return Err(EditError::Duplicate(name.to_string()));
    }
    let parent = parent_of(name)
        .ok_or_else(|| EditError::Invalid(format!("`{name}` has no parent group")))?;
    let parent_loc = locate(xml, parent)?; // errors if the parent group is missing

    // Insert after the last existing component whose name is under `parent.`, so
    // siblings stay grouped; fall back to right after the parent element.
    let prefix = format!("{parent}.");
    let mut anchor_end = parent_loc.range.end;
    let mut anchor_for_indent = parent_loc.range.start;
    {
        let doc = parse_xml(xml)?;
        for n in doc.descendants().filter(is_real_component) {
            // Anchor on the last *direct* child of `parent` — one whose Name is
            // exactly one segment deeper. `starts_with(&prefix)` alone also
            // matches a grandchild like `Root.Engine.Sub.Deep`, which would drop
            // the new sibling after a sub-group's components — and, in nested
            // layouts, after the parent group's closing tags, outside it (#8).
            if let Some(nm) = n.attribute("Name")
                && let Some(rest) = nm.strip_prefix(&prefix)
                && !rest.is_empty()
                && !rest.contains('.')
                && n.range().end > anchor_end
            {
                anchor_end = n.range().end;
                anchor_for_indent = n.range().start;
            }
        }
    }
    let indent = indent_at(xml, anchor_for_indent).to_string();

    let element = match body(&indent) {
        None => format!(
            "\n{indent}<Component Classname=\"{classname}\"{attrs} Name=\"{}\"/>",
            xml_escape(name)
        ),
        Some(inner) => format!(
            "\n{indent}<Component Classname=\"{classname}\"{attrs} Name=\"{}\">{inner}\n{indent}</Component>",
            xml_escape(name)
        ),
    };

    let mut out = String::with_capacity(xml.len() + element.len());
    out.push_str(&xml[..anchor_end]);
    out.push_str(&element);
    out.push_str(&xml[anchor_end..]);

    // Mirror the new component into the `<Organisation>` view tree so M1-Build
    // shows it and can bind its Properties (no-op if the project has no view tree).
    let leaf = name.rsplit('.').next().unwrap_or(name);
    if let Some(synced) = org_insert_child(&out, parent, leaf)? {
        out = synced;
    }
    Ok(out)
}

/// The body M1-Build writes for a value component (Channel/Parameter): a `<Props>`
/// when any of type/unit/security is set, otherwise the empty `<Comment/>`
/// placeholder it emits for a default insert.
fn value_body(
    indent: &str,
    ty: Option<&str>,
    unit: Option<&str>,
    security: Option<&str>,
) -> Option<String> {
    let props = build_props(ty, unit, security);
    if props.is_empty() {
        Some(format!("\n{indent} <Comment/>"))
    } else {
        Some(format!("\n{indent} {props}"))
    }
}

/// The conventional backing-script path for a script component: the fully-qualified
/// name with the leading `Root.` dropped, plus `.m1scr`
/// (`Root.Control.Drive State.Update` → `Control.Drive State.Update.m1scr`). This is
/// the `Filename` M1-Build stores and the file it creates/renames under `Scripts/`.
pub fn script_relpath(name: &str) -> String {
    let stem = m1_workspace::strip_root(name);
    format!("{stem}.m1scr")
}

/// Create a `BuiltIn.Channel` under its (existing) parent group. `ty`/`unit`/
/// `security` are optional; with none set the element is the bare `<Comment/>`
/// form M1-Build writes by default.
pub fn create_channel(
    xml: &str,
    name: &str,
    ty: Option<&str>,
    unit: Option<&str>,
    security: Option<&str>,
) -> Result<String, EditError> {
    validate_name_segment(name)?;
    if let Some(t) = ty {
        validate_type(t)?;
    }
    if let Some(s) = security {
        validate_security(xml, s)?;
    }
    validate_unit(unit)?;
    insert_component(xml, name, "BuiltIn.Channel", "", |indent| {
        value_body(indent, ty, unit, security)
    })
}

/// Create a `BuiltIn.Parameter` (a value tunable in M1 Tune) under its parent.
/// Same shape as [`create_channel`].
pub fn create_parameter(
    xml: &str,
    name: &str,
    ty: Option<&str>,
    unit: Option<&str>,
    security: Option<&str>,
) -> Result<String, EditError> {
    validate_name_segment(name)?;
    if let Some(t) = ty {
        validate_type(t)?;
    }
    if let Some(s) = security {
        validate_security(xml, s)?;
    }
    validate_unit(unit)?;
    insert_component(xml, name, "BuiltIn.Parameter", "", |indent| {
        value_body(indent, ty, unit, security)
    })
}

/// Create a `BuiltIn.Constant` under its (existing) parent group, with the
/// literal `Value` M1-Build shows in the *Value* row (`<Props Value="…"/>` —
/// the corpus shape, e.g. a CAN bus selector `Value="CAN Bus 1"`).
pub fn create_constant(xml: &str, name: &str, value: &str) -> Result<String, EditError> {
    validate_name_segment(name)?;
    if value.trim().is_empty() {
        return Err(EditError::Invalid(
            "constant value must not be empty".into(),
        ));
    }
    insert_component(xml, name, "BuiltIn.Constant", "", |indent| {
        Some(format!(
            "\n{indent} <Props Value=\"{}\"/>",
            xml_escape(value)
        ))
    })
}

/// Set (or replace) an existing `BuiltIn.Constant`'s literal `Value`
/// (`<Props Value="…">`) — the M1-Build *Value* row, e.g. a CAN-bus selector
/// from `CAN Bus 1` to `CAN Bus 2`. The write-side counterpart of
/// [`create_constant`]: change a constant in place rather than delete-and-recreate
/// (which would lose its other Props — security, tags, comment).
///
/// The target must be a `BuiltIn.Constant` (the value-bearing class); any other
/// class is rejected rather than silently splicing a stray `Value` attribute onto
/// a `<Props>` that has no *Value* row.
pub fn set_value(xml: &str, component: &str, value: &str) -> Result<String, EditError> {
    if value.trim().is_empty() {
        return Err(EditError::Invalid(
            "constant value must not be empty".into(),
        ));
    }
    let loc = locate(xml, component)?;
    if loc.classname != "BuiltIn.Constant" {
        return Err(EditError::Invalid(format!(
            "`{component}` is a {} — only BuiltIn.Constant components have a Value row",
            loc.classname
        )));
    }
    set_props_attr(xml, component, "Value", value)
}

/// One axis of a [`create_table`] table: the source channel reference and an
/// optional `MaxSites` site count.
#[derive(Debug, Clone)]
pub struct TableAxis {
    pub source: String,
    pub sites: Option<u32>,
}

/// Create a `BuiltIn.Table` under its (existing) parent group, with 1–3 axes
/// (X/Y/Z, in that order — the corpus shape: `<Props Security NumAxes>` wrapping
/// `<Axis>` with `<X/Y/Z Source MaxSites>` children, then `<Comment/>`).
///
/// Axis sources may be given as absolute `Root.…` component paths — they are
/// validated against the project and rewritten to the group-relative
/// `Parent.…` form M1-Build stores (same convention as `SelectedTrigger`) — or
/// passed through verbatim when already relative. M1-Build generates the
/// table's `Caps="AutoCreated"` companions (`.Value`, `.Init`, `.Update`) when
/// it next opens the project, exactly as it does for a table created in its UI.
pub fn create_table(
    xml: &str,
    name: &str,
    axes: &[TableAxis],
    security: Option<&str>,
) -> Result<String, EditError> {
    validate_name_segment(name)?;
    if axes.is_empty() || axes.len() > 3 {
        return Err(EditError::Invalid(format!(
            "a table needs 1–3 axes (X, then Y, then Z), got {}",
            axes.len()
        )));
    }
    if let Some(s) = security {
        validate_security(xml, s)?;
    }

    // Resolve each axis source: absolute paths must exist and become
    // group-relative (relative to the table itself, like SelectedTrigger).
    let mut resolved: Vec<TableAxis> = Vec::with_capacity(axes.len());
    for axis in axes {
        let source = if axis.source.starts_with("Root.") || axis.source == "Root" {
            if !exists(xml, &axis.source)? {
                return Err(EditError::Invalid(format!(
                    "axis source `{}` does not exist in the project",
                    axis.source
                )));
            }
            build_trigger(name, &axis.source)
        } else {
            axis.source.clone()
        };
        resolved.push(TableAxis {
            source,
            sites: axis.sites,
        });
    }

    let mut props_attrs = String::new();
    if let Some(s) = security {
        props_attrs.push_str(&format!(" Security=\"{}\"", xml_escape(s)));
    }
    props_attrs.push_str(&format!(" NumAxes=\"{}\"", resolved.len()));

    insert_component(xml, name, "BuiltIn.Table", "", |indent| {
        let mut axis_lines = String::new();
        for (letter, axis) in ["X", "Y", "Z"].iter().zip(&resolved) {
            let sites = match axis.sites {
                Some(n) => format!(" MaxSites=\"{n}\""),
                None => String::new(),
            };
            axis_lines.push_str(&format!(
                "\n{indent}   <{letter} Source=\"{}\"{sites}/>",
                xml_escape(&axis.source)
            ));
        }
        Some(format!(
            "\n{indent} <Props{props_attrs}>\n{indent}  <Axis>{axis_lines}\n{indent}  </Axis>\n{indent} </Props>\n{indent} <Comment/>"
        ))
    })
}

/// Create a `BuiltIn.GroupCompound` under its (existing) parent group.
pub fn create_group(xml: &str, name: &str) -> Result<String, EditError> {
    validate_name_segment(name)?;
    insert_component(xml, name, "BuiltIn.GroupCompound", "", |indent| {
        Some(format!("\n{indent} <Comment/>"))
    })
}

/// Create a `BuiltIn.FuncUser` scheduled function under its parent. M1-Build
/// stores the backing script as `Filename` and creates the empty `.m1scr` on disk
/// — the CLI creates that file (see [`script_relpath`]); the element itself is
/// self-closing.
pub fn create_scheduled_function(xml: &str, name: &str) -> Result<String, EditError> {
    validate_name_segment(name)?;
    validate_script_filename(&script_relpath(name))?;
    let attrs = format!(" Filename=\"{}\"", xml_escape(&script_relpath(name)));
    insert_component(xml, name, "BuiltIn.FuncUser", &attrs, |_| None)
}

/// Create a `BuiltIn.FuncUserParam` (parametric) function under its parent. Like a
/// scheduled function it carries a `Filename`, plus the empty `<Signature>` block
/// M1-Build writes for a new parametric function.
pub fn create_function(xml: &str, name: &str) -> Result<String, EditError> {
    validate_name_segment(name)?;
    validate_script_filename(&script_relpath(name))?;
    let attrs = format!(" Filename=\"{}\"", xml_escape(&script_relpath(name)));
    insert_component(xml, name, "BuiltIn.FuncUserParam", &attrs, |indent| {
        // Byte-for-byte the empty signature M1-Build emits; the CDATA lines sit at
        // column 0 (no indent), matching M1-Build's serialiser.
        Some(format!(
            "\n{i} <Signature Name=\"\">\n{i}  <Description>\n<![CDATA[]]>\n{i}  </Description>\n{i}  <DescriptionFull>\n<![CDATA[]]>\n{i}  </DescriptionFull>\n{i} </Signature>",
            i = indent
        ))
    })
}

/// Render the `<Props>` child for a value component from the optional type/unit/security.
pub(crate) fn build_props(ty: Option<&str>, unit: Option<&str>, security: Option<&str>) -> String {
    let mut attrs = String::new();
    if let Some(t) = ty {
        attrs.push_str(&format!(" Type=\"{}\"", xml_escape(t)));
    }
    if let Some(s) = security {
        attrs.push_str(&format!(" Security=\"{}\"", xml_escape(s)));
    }
    match unit {
        Some(u) => format!(
            "<Props{attrs}><Locale><Default Unit=\"{}\"/></Locale></Props>",
            xml_escape(u)
        ),
        None if attrs.is_empty() => String::new(),
        None => format!("<Props{attrs}/>"),
    }
}

/// Remove a component (and its whole subtree of components whose names start with
/// `name.`) from the project XML.
///
/// - If the component has direct children and `recursive` is `false`, returns
///   [`EditError::Invalid`].
/// - If any component's `SelectedTrigger` references a path that starts with
///   `name` (direct or descendant), refuse unless `force` is `true` — when
///   `force` is `false` the error message lists the referencing names.
/// - Also removes the preceding indentation whitespace so the file stays tidy.
pub fn delete_component(
    xml: &str,
    name: &str,
    recursive: bool,
    force: bool,
) -> Result<String, EditError> {
    // Locate the target first so we get a clean NoSuchComponent error.
    let _loc = locate(xml, name)?;

    let doc = parse_xml(xml)?;

    // Direct children: names that are exactly one segment deeper.
    let prefix = format!("{name}.");
    let has_children = doc.descendants().filter(is_real_component).any(|n| {
        n.attribute("Name")
            .and_then(|nm| nm.strip_prefix(&prefix))
            .map(|rest| !rest.contains('.'))
            == Some(true)
    });

    if has_children && !recursive {
        return Err(EditError::Invalid(format!(
            "`{name}` has child components — pass --recursive to delete the whole subtree"
        )));
    }

    // Referencing check: SelectedTrigger is group-relative; a reference to
    // `name` or a descendant resolves via the parent chain to that path.
    // Rather than re-resolving relative triggers (expensive), we check whether
    // the absolute path `name` itself or any descendant name is the target of a
    // trigger by looking for components that *use* this component as their clock
    // source — but triggers point at `Root.Events.*`, not at regular components.
    // The only cross-component path reference relevant to deletion is a component
    // whose SelectedTrigger resolves to a clock that is being deleted.
    //
    // More practically: if a group named e.g. `Root.Events` is deleted and it
    // contains an `On 100Hz` kernel, any script pointing at that kernel would
    // break.  We check for that by collecting all clock absolute paths under
    // `name` and seeing if any SelectedTrigger resolves to one of them.
    //
    // For ordinary (non-Events) components: no other component field holds an
    // absolute path to another component (confirmed by corpus grep — only
    // `SelectedTrigger` and even that is group-relative pointing at Events).
    // Single pass over the document: collect every deleted component's name and,
    // simultaneously, the subset of those names that are clocks
    // (`BuiltIn.EventKernel`).  Classifying clocks here avoids a fresh
    // `descendants()` walk per deleted name (which was O(deleted × total)).
    let mut deleted_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut deleted_clocks: std::collections::HashSet<String> = std::collections::HashSet::new();
    for n in doc.descendants().filter(is_real_component) {
        let Some(nm) = n.attribute("Name") else {
            continue;
        };
        if nm != name && !nm.starts_with(&prefix) {
            continue;
        }
        deleted_names.insert(nm.to_string());
        if n.attribute("Classname") == Some("BuiltIn.EventKernel") {
            deleted_clocks.insert(nm.to_string());
        }
    }

    // For every component NOT being deleted, resolve its SelectedTrigger and
    // see if it lands on a deleted clock.
    let mut referencing: Vec<String> = Vec::new();
    if !deleted_clocks.is_empty() {
        for n in doc
            .descendants()
            .filter(is_real_component)
            .filter(|n| n.attribute("Name").map(|nm| !deleted_names.contains(nm)) == Some(true))
        {
            let Some(owner) = n.attribute("Name") else {
                continue;
            };
            let Some(trigger) = n
                .children()
                .find(|c| c.has_tag_name("Props"))
                .and_then(|p| p.attribute("SelectedTrigger"))
            else {
                continue;
            };
            // Resolve the group-relative trigger to an absolute path.
            if let Some(abs) = resolve_trigger(owner, trigger)
                && deleted_clocks.contains(&abs)
            {
                referencing.push(format!("{owner} (SelectedTrigger)"));
            }
        }
    }

    // A table Axis Source / Reference Target / NameTarget that resolves into the
    // deleted subtree would also dangle (M1-Build Error 1338) — the orphan guard
    // used to check only SelectedTrigger, so deleting a channel used as a table
    // axis succeeded silently and produced an invalid project.
    for n in doc
        .descendants()
        .filter(is_real_component)
        .filter(|n| n.attribute("Name").map(|nm| !deleted_names.contains(nm)) == Some(true))
    {
        let Some(owner) = n.attribute("Name") else {
            continue;
        };
        let Some(props) = n.children().find(|c| c.has_tag_name("Props")) else {
            continue;
        };
        for (node, attr) in crate::query::reference_nodes(props)
            .flat_map(|node| crate::query::REFERENCE_ATTRS.map(|attr| (node, attr)))
        {
            let Some(v) = node.attribute(attr) else {
                continue;
            };
            if v.starts_with("$(") {
                continue;
            }
            if let Some(abs) = crate::query::resolve_node_reference(owner, node, v)
                && crate::query::reference_resolves(&abs, |p| deleted_names.contains(p))
            {
                referencing.push(format!("{owner} ({attr})"));
            }
        }
    }

    if !referencing.is_empty() && !force {
        referencing.sort();
        referencing.dedup();
        return Err(EditError::Invalid(format!(
            "cannot delete `{name}`: referenced by: {}; pass --force to delete anyway",
            referencing.join(", ")
        )));
    }

    // Collect the byte range of every element to remove (target + all descendants
    // in `deleted_names`), then splice them out right-to-left so earlier ranges
    // don't invalidate later byte offsets.
    //
    // IMPORTANT: descendants may not be contiguous in the serialised XML (a
    // real .m1prj lists components in a flat `<List>` with siblings of other
    // subtrees interspersed).  A single min→max span would accidentally erase
    // those intervening siblings, so each element is removed individually.
    let ranges_to_remove: Vec<(std::ops::Range<usize>, String)> = doc
        .descendants()
        .filter(is_real_component)
        .filter(|n| n.attribute("Name").map(|nm| deleted_names.contains(nm)) == Some(true))
        .map(|n| {
            // Extend the range backwards over the preceding indentation AND its
            // line break (LF or CRLF) so the deleted element's whole line goes,
            // leaving no blank line behind. Removal => empty (unescaped) replacement.
            let actual_start = line_extended_start(xml, n.range().start);
            (actual_start..n.range().end, String::new())
        })
        .collect();

    // Splice the removals out right-to-left so earlier ranges don't invalidate
    // later byte offsets.
    let mut result = apply_splices_desc(xml.to_string(), ranges_to_remove);

    // Remove the matching `<Organisation>` view node. Its descendants are nested
    // inside it, so the single removal takes the whole subtree with it — and the
    // line is consumed so no blank line is left behind (no-op without a view tree).
    if let Some((range, _)) = org_locate(&result, name)? {
        let start = line_extended_start(&result, range.start);
        result = splice(&result, start..range.end, "");
    }
    Ok(result)
}

/// Rename a component, updating its `Name` attribute and every `SelectedTrigger`
/// in the file whose resolved absolute path matches the old name or any of its
/// descendants.
///
/// `new_segment` must be a single identifier (no dots). Also updates the
/// `<Organisation>` view node and the `Filename` of every renamed script
/// component, and returns the rewritten XML plus the backing `.m1scr` files the
/// caller should rename on disk (old → new), matching M1-Build's UI rename.
/// Split a `This.`/`Parent.`-anchored reference value into its anchor prefix and
/// the target tail (`"Parent.Parent.Speed"` -> `("Parent.Parent.", "Speed")`,
/// `"This.Value"` -> `("This.", "Value")`, an absolute `"Root.X"` -> `("", "Root.X")`).
fn split_anchor(value: &str) -> (&str, &str) {
    if value == "This" {
        return (value, "");
    }
    if let Some(rest) = value.strip_prefix("This.") {
        return ("This.", rest);
    }
    if value.starts_with("Parent") {
        let mut i = 0;
        let mut rest = value;
        while let Some(r) = rest.strip_prefix("Parent.") {
            i = value.len() - r.len();
            rest = r;
        }
        if rest == "Parent" {
            return (value, "");
        }
        return (&value[..i], rest);
    }
    ("", value)
}

pub fn rename_component(
    xml: &str,
    old_name: &str,
    new_segment: &str,
) -> Result<(String, Vec<ScriptRename>), EditError> {
    // `--new-name` is the new *leaf* segment only. A dotted value here is the
    // classic misuse that silently produced a doubled path
    // (`Root.CAN.` + `Root.CAN.Foo`); reject it explicitly rather than corrupt
    // the project. (`validate_name_segment` is lenient — it only checks the last
    // dot-segment — because `create_group` legitimately takes a full path.)
    if new_segment.contains('.') {
        return Err(EditError::Invalid(format!(
            "--new-name must be a single segment with no dots, got `{new_segment}`; \
             pass just the new leaf name, e.g. `Motor`"
        )));
    }
    validate_name_segment(new_segment)?;

    // Compute what the new full name will be.
    let new_name = match parent_of(old_name) {
        Some(parent) => format!("{parent}.{new_segment}"),
        None => new_segment.to_string(),
    };

    if new_name == old_name {
        return Ok((xml.to_string(), Vec::<ScriptRename>::new()));
    }

    // Verify old_name exists and new_name does not.
    if !exists(xml, old_name)? {
        return Err(EditError::NoSuchComponent(old_name.to_string()));
    }
    if exists(xml, &new_name)? {
        return Err(EditError::Duplicate(new_name));
    }

    let old_prefix = format!("{old_name}.");
    let doc = parse_xml(xml)?;

    // Collect every component name that will be renamed (old_name and all descendants).
    let mut to_rename: Vec<(String, String)> = doc
        .descendants()
        .filter(is_real_component)
        .filter_map(|n| n.attribute("Name"))
        .filter(|nm| *nm == old_name || nm.starts_with(&old_prefix))
        .map(|nm| {
            let new = if nm == old_name {
                new_name.clone()
            } else {
                format!("{new_name}.{}", &nm[old_name.len() + 1..])
            };
            (nm.to_string(), new)
        })
        .collect();
    // Sort by document position (old names are unique so sort by old name length desc
    // then alpha to ensure longest match first when we splice).
    to_rename.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then(a.0.cmp(&b.0)));

    // Backing-script files M1-Build renames on disk: each renamed FuncUser/
    // FuncUserParam (or legacy MethodUser) maps its old → new `.m1scr` path.
    let mut script_renames = Vec::new();
    let mut script_owners = std::collections::HashSet::new();
    for (old, new) in &to_rename {
        let Some(node) = doc
            .descendants()
            .filter(is_real_component)
            .find(|n| n.attribute("Name") == Some(old.as_str()))
        else {
            continue;
        };
        if !node
            .attribute("Classname")
            .is_some_and(|c| c.contains("FuncUser") || c.contains("MethodUser"))
        {
            continue;
        }
        let old_path = node
            .attribute("Filename")
            .map(str::to_owned)
            .unwrap_or_else(|| script_relpath(old));
        let new_path = script_relpath(new);
        validate_script_filename(&old_path)?;
        validate_script_filename(&new_path)?;
        script_renames.push(ScriptRename {
            old: old_path,
            new: new_path,
        });
        script_owners.insert(new.as_str());
    }

    // A file shared with another component cannot move independently.
    let all_scripts = crate::query::script_components(xml)?;
    for rename in &script_renames {
        if all_scripts
            .iter()
            .filter(|script| script.filename == rename.old)
            .count()
            > 1
        {
            return Err(EditError::Invalid(format!(
                "backing script `{}` is shared by multiple components; refusing to disconnect them",
                rename.old
            )));
        }
    }

    // Now rewrite the XML.  We collect all Name attribute value ranges plus all
    // SelectedTrigger value ranges that need rewriting, then apply the splices
    // from right to left (highest offset first) so earlier splices don't
    // invalidate later byte offsets.
    //
    // Build a fresh parse (the above `doc` borrow is about to be consumed by the
    // new parse we need for offset collection).
    drop(doc);

    // We'll do multiple passes: first rename all Name attrs, then fix SelectedTriggers.
    // Because we're building a new string each pass, byte offsets stay valid within
    // each pass if we apply splices right-to-left.

    // Pass 1: rename Name attributes (largest-offset first).
    let mut result = xml.to_string();
    {
        let doc2 = parse_xml(&result)?;
        // Collect (offset, old_val, new_val) for each Name attr that needs changing.
        let mut renames: Vec<(std::ops::Range<usize>, String)> = Vec::new();
        for n in doc2.descendants().filter(is_real_component) {
            let Some(nm) = n.attribute("Name") else {
                continue;
            };
            if let Some((_, new)) = to_rename.iter().find(|(old, _)| old == nm) {
                let attr = n.attribute_node("Name").unwrap();
                renames.push((attr.range_value(), xml_escape(new)));
            }
        }
        result = apply_splices_desc(result, renames);
    }

    // Pass 2: fix SelectedTrigger references.
    // A SelectedTrigger is group-relative from the owning script.  We need to
    // find ones that resolve (via resolve_trigger) to an absolute path that
    // starts with old_name (with or without trailing dot).
    {
        let doc3 = parse_xml(&result)?;
        let mut trigger_fixes: Vec<(std::ops::Range<usize>, String)> = Vec::new();
        for n in doc3.descendants().filter(is_real_component) {
            // After pass 1, the owner's Name is already the NEW name.
            let Some(owner_new) = n.attribute("Name") else {
                continue;
            };
            // Get the OLD owner name (we renamed it, so reverse-map).
            let owner_old = to_rename
                .iter()
                .find(|(_, new)| new == owner_new)
                .map(|(old, _)| old.as_str())
                .unwrap_or(owner_new);

            let Some(props) = n.children().find(|c| c.has_tag_name("Props")) else {
                continue;
            };
            let Some(trigger_attr) = props.attribute_node("SelectedTrigger") else {
                continue;
            };
            let trigger_val = props.attribute("SelectedTrigger").unwrap();
            // Resolve using the OLD owner name.
            let Some(abs) = resolve_trigger(owner_old, trigger_val) else {
                continue;
            };
            // Does the absolute path match old_name or a descendant?
            let new_abs = if abs == old_name {
                new_name.clone()
            } else if let Some(rest) = abs.strip_prefix(&old_prefix) {
                format!("{new_name}.{rest}")
            } else {
                continue; // not affected
            };
            // Rebuild the trigger as group-relative from the NEW owner name.
            let new_trigger = build_trigger(owner_new, &new_abs);
            trigger_fixes.push((trigger_attr.range_value(), xml_escape(&new_trigger)));
        }
        result = apply_splices_desc(result, trigger_fixes);
    }

    // Rewrite references in the owner's old scope, preserving anchors whenever
    // they still resolve to the intended target after the move.
    {
        let doc = parse_xml(&result)?;
        let mut ref_fixes = Vec::new();
        for n in doc.descendants().filter(is_real_component) {
            let Some(owner_new) = n.attribute("Name") else {
                continue;
            };
            let owner_old = to_rename
                .iter()
                .find(|(_, new)| new == owner_new)
                .map(|(old, _)| old.as_str())
                .unwrap_or(owner_new);
            let Some(props) = n.children().find(|c| c.has_tag_name("Props")) else {
                continue;
            };
            for (node, attr) in crate::query::reference_nodes(props)
                .flat_map(|node| crate::query::REFERENCE_ATTRS.map(|attr| (node, attr)))
            {
                let Some(ra) = node.attribute_node(attr) else {
                    continue;
                };
                let value = ra.value();
                if value.starts_with("$(") {
                    continue;
                }
                let Some(abs) = crate::query::resolve_node_reference(owner_old, node, value) else {
                    continue;
                };
                let new_abs = if abs == old_name {
                    new_name.clone()
                } else if let Some(rest) = abs.strip_prefix(&old_prefix) {
                    format!("{new_name}.{rest}")
                } else {
                    abs
                };
                if crate::query::resolve_node_reference(owner_new, node, value).as_deref()
                    == Some(&new_abs)
                {
                    continue;
                }
                let (anchor, _) = split_anchor(value);
                let new_value = if anchor.is_empty() {
                    new_abs
                } else {
                    let base = crate::query::resolve_node_reference(
                        owner_new,
                        node,
                        anchor.trim_end_matches('.'),
                    );
                    match base.and_then(|base| {
                        new_abs.strip_prefix(&format!("{base}.")).map(str::to_owned)
                    }) {
                        Some(tail) => format!("{anchor}{tail}"),
                        None => new_abs,
                    }
                };
                ref_fixes.push((ra.range_value(), xml_escape(&new_value)));
            }
        }
        result = apply_splices_desc(result, ref_fixes);
    }

    // Pass 3: update the `Filename` of every renamed script component to its new
    // conventional `.m1scr` path. Without this the renamed FuncUser/FuncUserParam
    // still points at its old backing file (a dangling reference); M1-Build
    // rewrites it (and renames the file — the CLI does that via `script_renames`).
    {
        let doc = parse_xml(&result)?;
        let mut fixes: Vec<(std::ops::Range<usize>, String)> = Vec::new();
        for n in doc.descendants().filter(is_real_component) {
            let Some(owner_new) = n.attribute("Name") else {
                continue;
            };
            // Only components we just renamed carry a `new` name; skip the rest.
            if !script_owners.contains(owner_new) {
                continue;
            }
            if let Some(fa) = n.attribute_node("Filename") {
                fixes.push((fa.range_value(), xml_escape(&script_relpath(owner_new))));
            }
        }
        result = apply_splices_desc(result, fixes);
    }

    // Pass 4: rename the matching `<Organisation>` view node. The view tree uses
    // short names with descendants nested inside, so ONLY this node's segment
    // changes — its children keep their (unchanged) short names. Navigate by the
    // OLD path: earlier passes rewrote `<List>` Names/triggers/Filenames but left
    // the view tree alone, so it still carries the old segment here. (No-op
    // without a view tree.) Missing this is what made M1-Build fail to load the
    // project ("Unable to find Properties for object 'Root.X'").
    if let Some((_, name_value)) = org_locate(&result, old_name)? {
        result = splice(&result, name_value, &xml_escape(new_segment));
    }

    Ok((result, script_renames))
}

// ---- validate ---------------------------------------------------------------

/// Build a group-relative `SelectedTrigger` value for `owner` pointing at
/// `abs_clock` (an absolute component path).
pub(crate) fn build_trigger(owner: &str, abs_clock: &str) -> String {
    let owner_segs: Vec<&str> = owner.split('.').collect();
    let clock_segs: Vec<&str> = abs_clock.split('.').collect();
    // Find the longest common ancestor prefix.
    let common = owner_segs
        .iter()
        .zip(clock_segs.iter())
        .take_while(|(a, b)| a == b)
        .count();
    // Number of times we climb from owner to the common ancestor.
    // owner has `owner_segs.len()` segments; we need to climb to `common` depth.
    // That means popping `owner_segs.len() - common` levels.
    let climb = owner_segs.len() - common;
    let parents = "Parent.".repeat(climb);
    let tail = clock_segs[common..].join(".");
    format!("{parents}{tail}")
}

/// Validate only the introduced leaf, so existing invalid names can be repaired.
pub(crate) fn validate_name_segment(name: &str) -> Result<(), EditError> {
    let segment = name.rsplit('.').next().unwrap_or(name);
    if segment.trim().is_empty() {
        return Err(EditError::Invalid(
            "name segment must not be empty or whitespace-only".into(),
        ));
    }
    if let Some(reason) = crate::validate::invalid_name_segment_reason(segment) {
        return Err(EditError::Invalid(format!(
            "invalid object name `{segment}`: {reason}"
        )));
    }
    Ok(())
}

/// Validate a flat backing-script filename on every supported host.
/// Directory paths and Windows device names are refused before filesystem edits.
pub fn validate_script_filename(filename: &str) -> Result<(), EditError> {
    let stem = filename
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix).is_some_and(|n| {
                matches!(
                    n,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        });
    if filename.is_empty()
        || matches!(filename, "." | "..")
        || filename.ends_with(['.', ' '])
        || filename.chars().any(|c| {
            c.is_control() || matches!(c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')
        })
        || device
    {
        return Err(EditError::Invalid(format!(
            "unsafe backing script filename `{filename}`: expected a portable filename inside Scripts"
        )));
    }
    Ok(())
}

/// Set (or replace) a component's `<Props Security="…">`.
pub fn set_security(xml: &str, component: &str, security: &str) -> Result<String, EditError> {
    validate_security(xml, security)?;
    set_props_attr(xml, component, "Security", security)
}

/// Set (or replace) a component's storage `Type`.
pub fn set_type(xml: &str, component: &str, ty: &str) -> Result<String, EditError> {
    validate_type(ty)?;
    set_props_attr(xml, component, "Type", ty)
}

/// Set a channel's storage class. `flash` writes the exact M1-Build form
/// `Storage="Flash"`; `volatile` removes the attribute because absence is the
/// serialised volatile value.
pub fn set_storage_class(
    xml: &str,
    component: &str,
    storage_class: &str,
) -> Result<String, EditError> {
    let loc = locate(xml, component)?;
    if loc.classname != "BuiltIn.Channel" {
        return Err(EditError::Invalid(format!(
            "`{component}` is a {} — storage class is supported only for BuiltIn.Channel",
            loc.classname
        )));
    }
    match storage_class.to_ascii_lowercase().as_str() {
        "flash" => set_props_attr(xml, component, "Storage", "Flash"),
        "volatile" => remove_props_attr(xml, component, "Storage"),
        _ => Err(EditError::Invalid(format!(
            "unknown storage class `{storage_class}`; valid: flash, volatile"
        ))),
    }
}

/// Set (or replace) a component's display unit (`<Props><Locale><Default Unit>`).
pub fn set_unit(xml: &str, component: &str, unit: &str) -> Result<String, EditError> {
    if unit.trim().is_empty() {
        return Err(EditError::Invalid("unit must not be empty".into()));
    }
    set_default_attr(xml, component, "Unit", unit)
}

/// Set (or replace) a component's display **Format** (`<Default Format>`, e.g.
/// `Hex`, `Default`) — the M1-Build *Display → Format* row.
pub fn set_format(xml: &str, component: &str, format: &str) -> Result<String, EditError> {
    if format.trim().is_empty() {
        return Err(EditError::Invalid("format must not be empty".into()));
    }
    set_default_attr(xml, component, "Format", format)
}

/// Set (or replace) a component's decimal places (`<Default DPS>`) — the
/// *Display → DPS* row. `dps` is a non-negative integer.
pub fn set_dps(xml: &str, component: &str, dps: u32) -> Result<String, EditError> {
    set_default_attr(xml, component, "DPS", &dps.to_string())
}

/// Set a component's display **Min/Max** (`<Default Min=… Max=…>`, in M1-Build's
/// `%.17e` form) — the *Display → Minimum/Maximum* rows. These are the display
/// clamp, distinct from the *Validation* `ValMin`/`ValMax` (see [`set_validation`]).
pub fn set_display_range(
    xml: &str,
    component: &str,
    min: f64,
    max: f64,
) -> Result<String, EditError> {
    if !min.is_finite() || !max.is_finite() {
        return Err(EditError::Invalid(
            "display bounds must be finite numbers".into(),
        ));
    }
    if min > max {
        return Err(EditError::Invalid(format!(
            "display min ({min}) must not exceed max ({max})"
        )));
    }
    let out = set_default_attr(xml, component, "Min", &format_motec_float(min))?;
    set_default_attr(&out, component, "Max", &format_motec_float(max))
}

/// Set (or replace) an attribute on a value component's `<Props><Locale><Default>`
/// element — the Display-section fields (Unit/Format/DPS/Min/Max). Creates the
/// `<Props>`/`<Locale>`/`<Default>` chain as needed; reuses an existing
/// `<Default>` (so a sibling DPS/Format/unit is never orphaned by a duplicate
/// `<Locale>`).
fn set_default_attr(
    xml: &str,
    component: &str,
    attr: &str,
    value: &str,
) -> Result<String, EditError> {
    let xml = ensure_props(xml, component)?;

    // Replace the value of the real `<Default attr>`, located via the XML parser
    // so a match inside a comment or an unrelated element is never mutated (#7).
    if let Some(v_range) = default_attr_value_range(&xml, component, attr)? {
        return Ok(splice(&xml, v_range, &xml_escape(value)));
    }

    // A `<Default>` may already exist carrying other attributes but not this one
    // (the corpus is full of `<Default Unit="%" DPS="2"/>`). Add the attribute to
    // *that* element rather than appending a second `<Locale>`, which would
    // duplicate the element and orphan its siblings.
    if let Some(insert_at) = default_attr_insert_point(&xml, component, attr)? {
        let frag = format!(" {attr}=\"{}\"", xml_escape(value));
        return Ok(splice(&xml, insert_at..insert_at, &frag));
    }

    let loc = locate(&xml, component)?;
    let props_range = loc.props_range.expect("ensure_props guarantees <Props>");
    let pindent = indent_at(&xml, props_range.start).to_string();
    let props_text = &xml[props_range.clone()];

    // M1-Build's serialiser nests one space per level with every element on its
    // own line (same layout as `add_tag`'s `<List.UserTags>`).
    let block = format!(
        "\n{pindent} <Locale>\n{pindent}  <Default {attr}=\"{}\"/>\n{pindent} </Locale>",
        xml_escape(value)
    );
    let new_props = insert_child_into_element(props_text, &block, &pindent, "</Props>")?;
    Ok(splice(&xml, props_range, &new_props))
}

/// Point a script (`FuncUser`/`MethodUser`) at the `On <rate>` clock by setting its
/// `<Props SelectedTrigger="…">`. `rate` is either `"startup"` (case-insensitive)
/// or a frequency in Hz (e.g. `100`). The matching `Root.Events.On <…>` kernel must
/// exist in the project.
pub fn set_call_rate(xml: &str, script: &str, rate: &str) -> Result<String, EditError> {
    let loc = locate(xml, script)?;
    // BuiltIn.FuncUserParam is a parametric (called) function — it has no
    // SelectedTrigger slot and must never be scheduled.  Use suffix matching so
    // that "FuncUserParam" does not pass through as a "FuncUser" substring hit.
    if loc.classname.contains("FuncUserParam") {
        return Err(EditError::Invalid(format!(
            "`{script}` is a parametric function ({}) — FuncUserParam components \
             are called with arguments, not scheduled on a clock; \
             use a FuncUser or MethodUser instead",
            loc.classname
        )));
    }
    if !loc.classname.ends_with("FuncUser") && !loc.classname.contains("MethodUser") {
        return Err(EditError::Invalid(format!(
            "`{script}` is a {} — only FuncUser/MethodUser scripts have a call rate",
            loc.classname
        )));
    }
    // The clock leaf: "On Startup" or "On <N>Hz".
    let leaf = if rate.eq_ignore_ascii_case("startup") {
        "On Startup".to_string()
    } else {
        let n = rate.trim().trim_end_matches("Hz").trim();
        if n.is_empty() || !n.chars().all(|c| c.is_ascii_digit() || c == '.') {
            return Err(EditError::Invalid(format!(
                "rate must be `startup` or a number in Hz, got `{rate}`"
            )));
        }
        format!("On {n}Hz")
    };
    let clock = format!("Root.Events.{leaf}");
    if !exists(xml, &clock)? {
        let available = available_rates(xml)?;
        return Err(EditError::Invalid(format!(
            "no clock `{clock}` in the project; available: {}",
            available.join(", ")
        )));
    }
    // Trigger is group-relative. Reuse the shared longest-common-ancestor builder
    // (same one `create_table` and `rename_component` use) so all relative-path
    // construction agrees on the minimal `Parent.…` form M1-Build actually stores
    // — e.g. a script directly under `Root.Events` yields `Parent.<leaf>`, not the
    // non-minimal `Parent.Parent.Events.<leaf>`.
    let trigger = build_trigger(script, &clock);
    set_props_attr(xml, script, "SelectedTrigger", &trigger)
}

/// Set (or replace) a component's physical **Quantity** (`<Props Qty="…">`) — the
/// dimension M1-Build shows in the *Value → Quantity* row (e.g. `ratio`, `rad/s`,
/// `Hz`). This is distinct from the display *unit* (`set_unit` → `<Default Unit>`);
/// the quantity is the underlying physical kind, the unit a way of displaying it.
pub fn set_quantity(xml: &str, component: &str, qty: &str) -> Result<String, EditError> {
    if qty.trim().is_empty() {
        return Err(EditError::Invalid("quantity must not be empty".into()));
    }
    set_props_attr(xml, component, "Qty", qty)
}

/// Set (or replace) a component's **Comment** — the description M1-Build shows in
/// the *Comment* row. Stored the way M1-Build's serialiser writes it: a CDATA
/// block on its own line starting in the first column,
/// `<Comment>\n<![CDATA[text]]>\n  </Comment>` (the corpus form; the text may be
/// HTML, e.g. `<p>`/`<strong>` from M1-Build's rich-text editor). An empty
/// `text` clears back to the `<Comment/>` placeholder (#44).
pub fn set_comment(xml: &str, component: &str, text: &str) -> Result<String, EditError> {
    let new_element = |indent: &str| {
        if text.is_empty() {
            "<Comment/>".to_string()
        } else {
            // A literal `]]>` inside CDATA must be split across two sections —
            // the standard CDATA escape.
            let escaped = text.replace("]]>", "]]]]><![CDATA[>");
            format!("<Comment>\n<![CDATA[{escaped}]]>\n{indent}</Comment>")
        }
    };

    // Replace the existing <Comment> in place.
    if let Some(range) = comment_range(xml, component)? {
        let indent = indent_at(xml, range.start).to_string();
        return Ok(splice(xml, range, &new_element(&indent)));
    }

    // No <Comment> yet (hand-edited or self-closing component): add one as the
    // last child, where the create verbs and M1-Build's serialiser put it.
    let loc = locate(xml, component)?;
    let elem = &xml[loc.range.clone()];
    let indent = indent_at(xml, loc.range.start).to_string();
    let child_indent = format!("{indent} ");
    if props_self_closing(elem) {
        let child_block = format!("\n{child_indent}{}", new_element(&child_indent));
        let new = reopen_self_closing(elem, &child_block, &format!("\n{indent}</Component>"));
        Ok(splice(xml, loc.range, &new))
    } else {
        // Insert before </Component>, replacing the whitespace run that
        // precedes the close tag so the layout stays M1-Build-shaped.
        let close = elem
            .rfind("</Component>")
            .ok_or_else(|| EditError::Invalid("malformed <Component>".into()))?;
        let abs = loc.range.start + close;
        let trimmed_end = loc.range.start + elem[..close].trim_end().len();
        Ok(splice(
            xml,
            trimmed_end..abs,
            &format!("\n{child_indent}{}\n{indent}", new_element(&child_indent)),
        ))
    }
}

/// Create a `BuiltIn.Reference` under its (existing) parent group — the alias
/// mechanism that surfaces a channel defined elsewhere (175 of them in the EV
/// corpus). The user-authored corpus shape is a bare self-closing component; an
/// explicit `target` adds the `<Props TargetCreation="AutoParam" Target="…"/>`
/// form (targets are component-relative, e.g. `This.Value`). `Caps="AutoCreated"`
/// is never emitted — that marker belongs to M1-Build's own companions (#45).
pub fn create_reference(xml: &str, name: &str, target: Option<&str>) -> Result<String, EditError> {
    validate_name_segment(name)?;
    if let Some(t) = target
        && t.trim().is_empty()
    {
        return Err(EditError::Invalid("target must not be empty".into()));
    }
    insert_component(xml, name, "BuiltIn.Reference", "", |indent| {
        target.map(|t| {
            format!(
                "\n{indent} <Props TargetCreation=\"AutoParam\" Target=\"{}\"/>",
                xml_escape(t)
            )
        })
    })
}

/// Set the *Validation* of a value component (the M1-Build *Validation* section).
/// `kind` is `MinMax` (then `min`/`max` are required) or `None`/`none` (clears the
/// `Validation`/`ValMin`/`ValMax` attributes). Bounds are written in the
/// `%.17e` form M1-Build uses (see `format_motec_float`).
pub fn set_validation(
    xml: &str,
    component: &str,
    kind: &str,
    min: Option<f64>,
    max: Option<f64>,
) -> Result<String, EditError> {
    match kind {
        "None" | "none" => {
            let mut out = remove_props_attr(xml, component, "Validation")?;
            out = remove_props_attr(&out, component, "ValMin")?;
            out = remove_props_attr(&out, component, "ValMax")?;
            Ok(out)
        }
        "MinMax" => {
            let min = min.ok_or_else(|| {
                EditError::Invalid("MinMax validation needs --min and --max".into())
            })?;
            let max = max.ok_or_else(|| {
                EditError::Invalid("MinMax validation needs --min and --max".into())
            })?;
            if !min.is_finite() || !max.is_finite() {
                return Err(EditError::Invalid(
                    "validation bounds must be finite numbers".into(),
                ));
            }
            if min > max {
                return Err(EditError::Invalid(format!(
                    "validation min ({min}) must not exceed max ({max})"
                )));
            }
            // `set_props_attr` prepends a freshly-added attribute right after
            // `<Props`, so insert in reverse (ValMax, ValMin, Validation) to leave
            // the triple reading `Validation ValMin ValMax` left-to-right as
            // M1-Build writes it. (A pre-existing attribute is replaced in place,
            // so re-running keeps the order.)
            let mut out = set_props_attr(xml, component, "ValMax", &format_motec_float(max))?;
            out = set_props_attr(&out, component, "ValMin", &format_motec_float(min))?;
            out = set_props_attr(&out, component, "Validation", "MinMax")?;
            Ok(out)
        }
        other => Err(EditError::Invalid(format!(
            "unknown validation type `{other}`; valid: MinMax, None"
        ))),
    }
}

/// Format a bound the way M1-Build serialises `ValMin`/`ValMax`: C `%.17e` —
/// a single mantissa digit, 17 fractional digits, lowercase `e`, an explicit
/// sign and a ≥2-digit exponent (`1.00000000000000000e+00`). M1 re-reads the
/// value as the same `f64` regardless, but matching the form keeps diffs clean.
pub(crate) fn format_motec_float(v: f64) -> String {
    // Non-finite values produce nonsense tokens ("NaNe+00", "infe+00") that
    // M1-Build can't parse back as an f64. Callers must reject them first
    // (set_validation / set_display_range guard at the user-facing boundary).
    debug_assert!(v.is_finite(), "format_motec_float requires a finite value");
    let s = format!("{v:.17e}"); // e.g. "1.00000000000000000e0", "5.00000000000000000e-1"
    let (mantissa, exp) = s.split_once('e').unwrap_or((s.as_str(), "0"));
    let (sign, digits) = match exp.strip_prefix('-') {
        Some(d) => ('-', d),
        None => ('+', exp.strip_prefix('+').unwrap_or(exp)),
    };
    format!("{mantissa}e{sign}{digits:0>2}")
}

/// Add a user **Tag** to a component (`<Props><List.UserTags><Entry Value="tag"/>`).
/// This is the *Tags* row in M1-Build's Properties; a component missing a tag its
/// class requires is what M1-Build's *Validate Project* reports as
/// "Mandatory tag not selected". Creates `<Props>` and/or `<List.UserTags>` as
/// needed; idempotent (a tag already present leaves the file unchanged).
pub fn add_tag(xml: &str, component: &str, tag: &str) -> Result<String, EditError> {
    if tag.trim().is_empty() {
        return Err(EditError::Invalid("tag must not be empty".into()));
    }
    let xml = ensure_props(xml, component)?;
    if user_tags(&xml, component)?.iter().any(|t| t == tag) {
        return Ok(xml); // already present
    }
    let entry = format!("<Entry Value=\"{}\"/>", xml_escape(tag));

    // A <List.UserTags> already exists: append the entry inside it, on its own
    // line one space deeper than the element — M1-Build's serialiser puts every
    // <Entry> on its own line (see any List.UserTags in a real project).
    if let Some(range) = user_tags_range(&xml, component)? {
        let indent = indent_at(&xml, range.start).to_string();
        let text = &xml[range.clone()];
        let block = format!("\n{indent} {entry}");
        let new = insert_child_into_element(text, &block, &indent, "</List.UserTags>")?;
        return Ok(splice(&xml, range, &new));
    }

    // No <List.UserTags> yet: add one inside <Props>, nested one space per level
    // at the <Props> indentation (M1-Build's layout).
    let loc = locate(&xml, component)?;
    let props_range = loc.props_range.expect("ensure_props guarantees <Props>");
    let pindent = indent_at(&xml, props_range.start).to_string();
    let props_text = &xml[props_range.clone()];
    let block =
        format!("\n{pindent} <List.UserTags>\n{pindent}  {entry}\n{pindent} </List.UserTags>");
    let new_props = insert_child_into_element(props_text, &block, &pindent, "</Props>")?;
    Ok(splice(&xml, props_range, &new_props))
}

/// Remove a user tag from a component. Errors if the component does not carry that
/// tag. When the last tag is removed, the now-empty `<List.UserTags>` element is
/// dropped entirely (its whole line, if it was on its own line).
pub fn remove_tag(xml: &str, component: &str, tag: &str) -> Result<String, EditError> {
    let tags = user_tags(xml, component)?;
    if !tags.iter().any(|t| t == tag) {
        return Err(EditError::Invalid(format!(
            "`{component}` has no user tag `{tag}`"
        )));
    }
    let range = user_tags_range(xml, component)?
        .ok_or_else(|| EditError::Invalid("no <List.UserTags> to edit".into()))?;
    let remaining: Vec<String> = tags.into_iter().filter(|t| t != tag).collect();
    if remaining.is_empty() {
        // Drop the whole element, consuming its leading indentation+newline if it
        // sits on its own line (inline → just the element).
        let start = line_extended_start(xml, range.start);
        return Ok(splice(xml, start..range.end, ""));
    }
    // Rewrite the surviving entries one per line, one space deeper than the
    // element (M1-Build's serialiser layout — same as `add_tag`).
    let indent = indent_at(xml, range.start).to_string();
    let entries: String = remaining
        .iter()
        .map(|t| format!("\n{indent} <Entry Value=\"{}\"/>", xml_escape(t)))
        .collect();
    Ok(splice(
        xml,
        range,
        &format!("<List.UserTags>{entries}\n{indent}</List.UserTags>"),
    ))
}

/// Reject an empty/whitespace-only optional unit before it is written as
/// `<Default Unit=""/>`. Mirrors [`set_unit`]'s guard so the create verbs and
/// the setter agree. `None` (no unit element at all) is fine.
pub(crate) fn validate_unit(unit: Option<&str>) -> Result<(), EditError> {
    if let Some(u) = unit
        && u.trim().is_empty()
    {
        return Err(EditError::Invalid("unit must not be empty".into()));
    }
    Ok(())
}

/// Validate a `Security` value against the project's **declared** security groups
/// (`<SecurityMgr><SecurityRoles>`), since those are project-defined and may
/// include custom groups beyond the four standard ones (the real AV-M1 project
/// declares a `PDM` group, for instance). Only when the project has no
/// `<SecurityMgr>` element — minimal/test projects and the manual's "Automatic"
/// tag-derived security mode — do we fall back to [`SECURITY_LEVELS`].
pub(crate) fn validate_security(xml: &str, s: &str) -> Result<(), EditError> {
    match declared_security_roles(xml)? {
        Some(roles) if roles.iter().any(|r| r == s) => Ok(()),
        Some(roles) => Err(EditError::Invalid(format!(
            "unknown security group `{s}`; the project declares: {}",
            roles.join(", ")
        ))),
        None if SECURITY_LEVELS.contains(&s) => Ok(()),
        None => Err(EditError::Invalid(format!(
            "unknown security level `{s}`; valid: {}",
            SECURITY_LEVELS.join(", ")
        ))),
    }
}

pub(crate) fn validate_type(t: &str) -> Result<(), EditError> {
    // Primitive storage type — always valid.
    if STORAGE_TYPES.contains(&t) {
        return Ok(());
    }
    // Enum reference with `::` prefix: `::Namespace.Member`.
    // Require at least one non-empty segment before the dot and one after.
    if let Some(after_colons) = t.strip_prefix("::") {
        if let Some(dot) = after_colons.find('.') {
            let (ns, member) = after_colons.split_at(dot);
            let member = &member[1..]; // skip the '.'
            if !ns.is_empty() && !member.is_empty() {
                return Ok(());
            }
        }
        return Err(EditError::Invalid(format!(
            "malformed enum-ref type `{t}`; expected `::Namespace.Member`"
        )));
    }
    // Dotted qualified name: `Namespace.Member` (e.g. `MoTeC Types.Bar`).
    // Require non-empty segments on both sides of the first dot.
    if let Some(dot) = t.find('.') {
        let (before, after) = t.split_at(dot);
        let after = &after[1..]; // skip the '.'
        if !before.is_empty() && !after.is_empty() {
            return Ok(());
        }
        return Err(EditError::Invalid(format!(
            "malformed enum-ref type `{t}`; expected `Namespace.Member`"
        )));
    }
    Err(EditError::Invalid(format!(
        "unknown type `{t}`; valid primitives: {}",
        STORAGE_TYPES.join(", ")
    )))
}
