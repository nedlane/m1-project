//! Read-only comparison of project properties and optional calibration values.
//! Each file is indexed by M1 path, then by field and (for tables) site.
//! No script, module, DBC or other file referenced in the XML is opened.

use crate::EditError;
use crate::validate::{component_overrides_tags, component_tags};
use crate::xml::{is_real_component, parse_xml};
use roxmltree::Node;
use std::collections::{BTreeMap, BTreeSet};

type Site = [usize; 3];
type Field = (String, Option<Site>);
type Fields = BTreeMap<Field, String>;
type Snapshot = BTreeMap<(&'static str, String), Fields>;

/// One changed field. Missing attributes are distinct from empty strings.
#[derive(Debug, PartialEq, Eq)]
pub struct ProjectChange {
    /// `project`, `component` or `calibration`.
    pub section: &'static str,
    /// Dotted component name, or `Project` for the project header.
    pub path: String,
    /// Property name, e.g. `Props.Security`, `Parameter.Value` or `Body.Value`.
    pub field: String,
    /// Zero-based X, Y, Z coordinates of a table cell.
    pub site: Option<[usize; 3]>,
    /// The previous value, absent when the field was added.
    pub before: Option<String>,
    /// The proposed value, absent when the field was removed.
    pub after: Option<String>,
}

impl ProjectChange {
    /// Classify the field for reports.
    pub fn change(&self) -> &'static str {
        match (&self.before, &self.after) {
            (None, _) => "added",
            (_, None) => "removed",
            _ => "changed",
        }
    }
}

/// Compare two decoded project XML documents and, optionally, their
/// `(base, proposed)` configuration XML. Changes are sorted by section, path,
/// field and numeric site. A rename appears as a removal and an addition.
///
/// Compares project headers, component and Props attributes, function slots,
/// default display, axis settings, user tags and calibration cells. This
/// excludes scripts, the Organisation layout, descriptions and external
/// module definitions.
pub fn diff_projects(
    base: &str,
    project: &str,
    calibrations: Option<(&str, &str)>,
) -> Result<Vec<ProjectChange>, EditError> {
    let before = snapshot(base, calibrations.map(|pair| pair.0))
        .map_err(|e| EditError::Invalid(format!("base: {e}")))?;
    let after = snapshot(project, calibrations.map(|pair| pair.1))
        .map_err(|e| EditError::Invalid(format!("proposed: {e}")))?;
    let mut changes = Vec::new();
    let empty = Fields::new();
    for key in before.keys().chain(after.keys()).collect::<BTreeSet<_>>() {
        let old = before.get(key).unwrap_or(&empty);
        let new = after.get(key).unwrap_or(&empty);
        if old == new {
            continue;
        }
        for attr in old.keys().chain(new.keys()).collect::<BTreeSet<_>>() {
            let (a, b) = (old.get(attr), new.get(attr));
            if a == b {
                continue;
            }
            if decimal_field(old, attr)
                && decimal_field(new, attr)
                && let (Some(x), Some(y)) = (a.and_then(|v| decimal(v)), b.and_then(|v| decimal(v)))
                && x == y
            {
                continue;
            }
            changes.push(ProjectChange {
                section: key.0,
                path: key.1.clone(),
                field: attr.0.clone(),
                site: attr.1,
                before: a.cloned(),
                after: b.cloned(),
            });
        }
    }
    Ok(changes)
}

// Only fold decimal representations for fields with a known numeric type.
// A string such as "01" can otherwise be the exact name of an enum member.
fn decimal_field(fields: &Fields, (field, site): &Field) -> bool {
    if matches!(
        field.as_str(),
        "Props.ValMin" | "Props.ValMax" | "Display.Min" | "Display.Max"
    ) {
        return true;
    }
    let Some(prefix) = field.strip_suffix(".Value") else {
        return false;
    };
    let key = format!("{prefix}.Type");
    let ty = fields
        .get(&(key.clone(), *site))
        .or_else(|| fields.get(&(key, None)));
    matches!(
        ty.map(String::as_str),
        Some("f32" | "f64" | "FixedPoint7dps" | "fixed7dps")
    )
}

// Compare decimal spellings exactly. Converting through f64 could hide a
// change in the export. Keep the sign of zero and never expand an exponent.
fn decimal(raw: &str) -> Option<(bool, String, i64)> {
    let unsigned = raw.strip_prefix(['+', '-']).unwrap_or(raw);
    let (mantissa, exponent) = match unsigned.split_once(['e', 'E']) {
        Some((digits, exp)) => (digits, exp.parse::<i64>().ok()?),
        None => (unsigned, 0),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = format!("{whole}{fraction}");
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let nonzero = digits.trim_end_matches('0');
    let scale = if nonzero.is_empty() {
        0
    } else {
        exponent
            .checked_sub(i64::try_from(fraction.len()).ok()?)?
            .checked_add(i64::try_from(digits.len() - nonzero.len()).ok()?)?
    };
    Some((
        raw.starts_with('-'),
        nonzero.trim_start_matches('0').into(),
        scale,
    ))
}

fn child<'a, 'd>(parent: Node<'a, 'd>, name: &str) -> Result<Option<Node<'a, 'd>>, EditError> {
    let mut matches = parent.children().filter(|n| n.has_tag_name(name));
    let first = matches.next();
    if matches.next().is_some() {
        return Err(EditError::Invalid(format!(
            "duplicate <{name}> in <{}>",
            parent.tag_name().name()
        )));
    }
    Ok(first)
}

fn required<'a, 'd>(parent: Node<'a, 'd>, name: &str) -> Result<Node<'a, 'd>, EditError> {
    child(parent, name)?.ok_or_else(|| {
        EditError::Invalid(format!(
            "missing <{name}> in <{}>",
            parent.tag_name().name()
        ))
    })
}

fn name<'a>(node: Node<'a, '_>) -> Result<&'a str, EditError> {
    node.attribute("Name")
        .filter(|s| !s.split('.').any(|part| part.trim().is_empty()))
        .ok_or_else(|| {
            EditError::Invalid(format!(
                "missing or blank Name on <{}>",
                node.tag_name().name()
            ))
        })
}

fn insert(
    fields: &mut Fields,
    field: String,
    site: Option<Site>,
    value: &str,
) -> Result<(), EditError> {
    use std::collections::btree_map::Entry;
    match fields.entry((field, site)) {
        Entry::Vacant(slot) => {
            slot.insert(value.to_owned());
            Ok(())
        }
        Entry::Occupied(slot) => {
            let (field, site) = slot.key();
            let at = site.map(|s| format!(" at Site {s:?}")).unwrap_or_default();
            Err(EditError::Invalid(format!("duplicate field {field:?}{at}")))
        }
    }
}

fn attributes(fields: &mut Fields, node: Node<'_, '_>, prefix: &str) -> Result<(), EditError> {
    for attr in node.attributes().filter(|a| a.namespace().is_none()) {
        // The component name is the key. Tags use the same representation
        // whether M1 Build wrote SelectedTags, List.UserTags or both.
        if matches!(
            (prefix, attr.name()),
            ("", "Name") | ("Props.", "SelectedTags")
        ) {
            continue;
        }
        insert(
            fields,
            format!("{prefix}{}", attr.name()),
            None,
            attr.value(),
        )?;
    }
    Ok(())
}

fn snapshot(xml: &str, calibration: Option<&str>) -> Result<Snapshot, EditError> {
    let doc = parse_xml(xml)?;
    let root = doc.root_element();
    let project = if root.has_tag_name("Project") {
        root
    } else if root.has_tag_name("MoTeCM1BuildSession") {
        required(root, "Project")?
    } else {
        return Err(EditError::Invalid("expected an M1 project".into()));
    };
    let mut snapshot = Snapshot::new();
    let header = snapshot.entry(("project", "Project".into())).or_default();
    if let Some(writer) = root.attribute("ProductVersion") {
        insert(header, "ProductVersion".into(), None, writer)?;
    }
    for attr in ["FileFormat", "TargetHardware", "Name"] {
        if let Some(value) = project.attribute(attr) {
            insert(header, attr.into(), None, value)?;
        }
    }
    if let Some(system) = child(project, "System")? {
        for attr in [
            "VersionMajor",
            "VersionMinor",
            "VersionRelease",
            "VersionBuild",
        ] {
            if let Some(value) = system.attribute(attr) {
                insert(header, format!("System.{attr}"), None, value)?;
            }
        }
    }
    // Small standalone projects can contain a flat component list directly.
    // Never pick one representation silently if both are present.
    let direct = project.children().any(|n| n.has_tag_name("Component"));
    let list = match (child(project, "ComponentStream")?, direct) {
        (Some(stream), false) => required(stream, "List")?,
        (None, true) => project,
        (None, false) => return Err(EditError::Invalid("missing project component list".into())),
        (Some(_), true) => return Err(EditError::Invalid("mixed project component lists".into())),
    };
    // list-components and validate find real components throughout the
    // document. Refuse unfamiliar nesting instead of reporting false equality.
    if let Some(node) = doc.descendants().filter(is_real_component).find(|n| {
        n.parent_element() != Some(list) && !n.ancestors().any(|a| a.has_tag_name("Organisation"))
    }) {
        return Err(EditError::Invalid(format!(
            "unsupported nesting for component {:?} outside the flat component list",
            name(node)?
        )));
    }
    for node in list.children().filter(|n| n.has_tag_name("Component")) {
        let path = name(node)?;
        if node
            .attribute("Classname")
            .is_none_or(|s| s.trim().is_empty())
        {
            return Err(EditError::Invalid(format!("missing Classname on {path:?}")));
        }
        let fields =
            component_fields(node).map_err(|e| EditError::Invalid(format!("{path:?}: {e}")))?;
        if snapshot
            .insert(("component", path.into()), fields)
            .is_some()
        {
            return Err(EditError::Duplicate(path.into()));
        }
    }
    if let Some(cfg) = calibration {
        add_calibration(&mut snapshot, cfg)?;
    }
    Ok(snapshot)
}

fn component_fields(node: Node<'_, '_>) -> Result<Fields, EditError> {
    let mut fields = Fields::new();
    attributes(&mut fields, node, "")?;
    let mut axis = child(node, "Axis")?;
    if let Some(props) = child(node, "Props")? {
        attributes(&mut fields, props, "Props.")?;
        if let Some(locale) = child(props, "Locale")?
            && let Some(default) = child(locale, "Default")?
        {
            attributes(&mut fields, default, "Display.")?;
        }
        if let Some(tags) = child(props, "List.UserTags")? {
            // The validator merges the two tag forms. Catch malformed or
            // duplicate native entries before that merge can discard them.
            let mut seen = BTreeSet::new();
            for tag in tags.children().filter(|n| n.has_tag_name("Entry")) {
                let value = tag
                    .attribute("Value")
                    .filter(|v| !v.trim().is_empty())
                    .ok_or_else(|| EditError::Invalid("user tag has no Value".into()))?;
                if !seen.insert(value.to_ascii_lowercase()) {
                    return Err(EditError::Invalid(format!("duplicate user tag {value:?}")));
                }
            }
        }
        if component_overrides_tags(node) {
            // An explicit empty list suppresses inherited tags on generated
            // components. Track the override separately from its members.
            insert(&mut fields, "UserTags".into(), None, "explicit")?;
            for tag in component_tags(node) {
                insert(
                    &mut fields,
                    format!("UserTag.{}", tag.to_ascii_lowercase()),
                    None,
                    "present",
                )?;
            }
        }
        if let Some(nested) = child(props, "Axis")?
            && axis.replace(nested).is_some()
        {
            return Err(EditError::Invalid(
                "duplicate table axis definitions".into(),
            ));
        }
    }
    if let Some(axes) = axis {
        for dim in ["X", "Y", "Z"] {
            if let Some(entry) = child(axes, dim)? {
                insert(&mut fields, format!("Axis.{dim}"), None, "present")?;
                attributes(&mut fields, entry, &format!("Axis.{dim}."))?;
            }
        }
    }
    if let Some(signature) = child(node, "Signature")? {
        signature_fields(&mut fields, signature)?;
    }
    Ok(fields)
}

fn signature_fields(fields: &mut Fields, signature: Node<'_, '_>) -> Result<(), EditError> {
    // 10108 stores a single return type on Signature, 10109 puts it in
    // the first Return slot. Slot order is part of the calling convention.
    let legacy = signature
        .attribute("ReturnType")
        .filter(|ty| !ty.is_empty());
    if let Some(ty) = legacy {
        insert(fields, "Return[0].Type".into(), None, ty)?;
    }
    for (group, tag) in [("Params", "Param"), ("Returns", "Return")] {
        if let Some(list) = child(signature, group)? {
            for (i, slot) in list.children().filter(|n| n.has_tag_name(tag)).enumerate() {
                if tag == "Return" && legacy.is_some() {
                    return Err(EditError::Invalid("mixed return type declarations".into()));
                }
                if slot.attribute("Type").is_none_or(|s| s.trim().is_empty()) {
                    return Err(EditError::Invalid(format!("missing Type on {tag}[{i}]")));
                }
                attributes(fields, slot, &format!("{tag}[{i}]."))?;
            }
        }
    }
    Ok(())
}

fn add_calibration(snapshot: &mut Snapshot, xml: &str) -> Result<(), EditError> {
    let doc = roxmltree::Document::parse(xml)
        .map_err(|e| EditError::Invalid(format!("invalid .m1cfg XML: {e}")))?;
    if !doc.root_element().has_tag_name("Configuration") {
        return Err(EditError::Invalid(
            "expected a <Configuration> calibration".into(),
        ));
    }
    let mut read_cells = 0;
    for node in doc
        .descendants()
        .filter(|n| n.has_tag_name("Parameter") || n.has_tag_name("Table"))
    {
        // Real exports often omit Root. Preserve exact paths in other
        // namespaces and retain unmatched entries from inherited modules.
        let raw = name(node)?;
        let rooted = m1_workspace::qualify_root(raw);
        let path = if rooted != raw && snapshot.contains_key(&("component", raw.into())) {
            if snapshot.contains_key(&("component", rooted.as_ref().into())) {
                return Err(EditError::Invalid(format!(
                    "ambiguous calibration path {raw:?} matches both {raw:?} and {rooted:?}"
                )));
            }
            raw.to_owned()
        } else {
            rooted.into_owned()
        };
        if !node
            .parent_element()
            .is_some_and(|p| p.has_tag_name("Group") || p.has_tag_name("Configuration"))
        {
            return Err(EditError::Invalid(format!(
                "unexpected calibration entry {path:?}"
            )));
        }
        let mut fields = Fields::new();
        let result = if node.has_tag_name("Parameter") {
            required(node, "Cell")
                .and_then(|cell| record_cell(&mut fields, "Parameter", None, cell))
        } else {
            table_fields(&mut fields, node)
        };
        result.map_err(|e| EditError::Invalid(format!("calibration {path:?}: {e}")))?;
        read_cells += fields
            .keys()
            .filter(|(field, _)| field.ends_with(".Value"))
            .count();
        if snapshot
            .insert(("calibration", path.clone()), fields)
            .is_some()
        {
            return Err(EditError::Invalid(format!(
                "duplicate calibration path {path:?}"
            )));
        }
    }
    if read_cells != doc.descendants().filter(|n| n.has_tag_name("Cell")).count() {
        return Err(EditError::Invalid(
            "unexpected <Cell> outside a parameter or table block".into(),
        ));
    }
    Ok(())
}

fn record_cell(
    fields: &mut Fields,
    part: &str,
    site: Option<Site>,
    cell: Node<'_, '_>,
) -> Result<(), EditError> {
    if cell.children().any(|n| n.is_element()) {
        return Err(EditError::Invalid("expected text inside <Cell>".into()));
    }
    let text: String = cell
        .children()
        .filter(|n| n.is_text())
        .filter_map(|n| n.text())
        .collect();
    // m1-cfg-export uses blank scalar cells for parameters awaiting a
    // value. A table's body and breakpoints must each have an actual value.
    if site.is_some() && text.trim().is_empty() {
        return Err(EditError::Invalid(format!("empty table cell in {part}")));
    }
    insert(fields, format!("{part}.Value"), site, text.trim())?;
    for attr in ["Type", "Unit"] {
        if let Some(value) = cell.attribute(attr) {
            insert(fields, format!("{part}.{attr}"), site, value)?;
        }
    }
    Ok(())
}

fn table_fields(fields: &mut Fields, table: Node<'_, '_>) -> Result<(), EditError> {
    let mut shape = [1; 3];
    let mut axes = 0;
    for (index, part) in ["X", "Y", "Z"].into_iter().enumerate() {
        if let Some(axis) = child(table, part)? {
            if axes != index {
                return Err(EditError::Invalid(format!("missing axis before {part}")));
            }
            let cells = required(axis, "Cells")?;
            shape[index] = cells.children().filter(|n| n.has_tag_name("Cell")).count();
            let mut extent = [1; 3];
            extent[index] = shape[index];
            record_cells(fields, part, cells, extent)?;
            axes += 1;
        }
    }
    if axes == 0 {
        return Err(EditError::Invalid("missing table X axis".into()));
    }
    let body = required(required(table, "Body")?, "Cells")?;
    record_cells(fields, "Body", body, shape)
}

fn record_cells(
    fields: &mut Fields,
    part: &str,
    cells: Node<'_, '_>,
    shape: Site,
) -> Result<(), EditError> {
    let expected = shape
        .into_iter()
        .try_fold(1usize, usize::checked_mul)
        .ok_or_else(|| EditError::Invalid("table dimensions overflow".into()))?;
    let entries = cells.children().filter(|n| n.has_tag_name("Cell"));
    let count = entries.clone().count();
    if count == 0 || count != expected {
        return Err(EditError::Invalid(format!(
            "invalid {part} cell count {count} for dimensions {shape:?}"
        )));
    }
    for attr in ["Type", "Unit"] {
        if let Some(value) = cells.attribute(attr) {
            insert(fields, format!("{part}.{attr}"), None, value)?;
        }
    }
    let addressed = entries.clone().any(|cell| cell.has_attribute("Site"));
    for (index, cell) in entries.enumerate() {
        let site = if let Some(raw) = cell.attribute("Site") {
            let mut site = [0; 3];
            let bad = || EditError::Invalid(format!("invalid {part} Site {raw:?}"));
            for (axis, coord) in raw.split(',').enumerate() {
                let value = coord.trim().parse::<usize>().map_err(|_| bad())?;
                if axis >= 3 || value >= shape[axis] {
                    return Err(bad());
                }
                site[axis] = value;
            }
            site
        } else if addressed {
            return Err(EditError::Invalid(format!(
                "{part} mixes addressed and unaddressed cells"
            )));
        } else {
            // Implicit M1 body order is X fastest, then Y, then Z. For an
            // axis vector the other two extents are always one.
            [
                index % shape[0],
                index / shape[0] % shape[1],
                index / shape[0] / shape[1],
            ]
        };
        record_cell(fields, part, Some(site), cell)?;
    }
    Ok(())
}
