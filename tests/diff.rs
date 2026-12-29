//! Synthetic regression cases for firmware and calibration reviews.
use m1_project::diff_projects;

fn project(props: &str) -> String {
    format!(
        r#"<Project Name="Bench"><Component Classname="BuiltIn.Parameter" Name="Root.Fan.Limit">{props}</Component></Project>"#
    )
}

#[test]
fn inherited_tags_differ_from_an_explicit_empty_override() {
    let inherited = project("<Props/>");
    let empty = project("<Props><List.UserTags/></Props>");
    let changes = diff_projects(&inherited, &empty, None).unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].field, "UserTags");
    assert_eq!(changes[0].before, None);
    let legacy = project(r#"<Props SelectedTags="Vehicle Normal"/>"#);
    let native = project(
        r#"<Props><List.UserTags><Entry Value="normal"/><Entry Value="Vehicle"/></List.UserTags></Props>"#,
    );
    assert!(diff_projects(&legacy, &native, None).unwrap().is_empty());
}

#[test]
fn compare_table_values_by_site_and_reject_ambiguous_coordinates() {
    let prj = project("<Props/>");
    let old = r#"<Configuration><Table Name="Fan.Map">
        <X><Cells><Cell>0</Cell><Cell>1</Cell></Cells></X>
        <Body><Cells Type="f32"><Cell>1.0</Cell><Cell>3.0</Cell></Cells></Body>
    </Table></Configuration>"#;
    let new = old.replace("Fan.Map", "Root.Fan.Map").replace(
        "<Cell>1.0</Cell><Cell>3.0</Cell>",
        r#"<Cell Site="1,0,0">3.5</Cell><Cell Site="0,0,0">1e0</Cell>"#,
    );
    let changes = diff_projects(&prj, &prj, Some((old, &new))).unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].site, Some([1, 0, 0]));
    assert_eq!(changes[0].before.as_deref(), Some("3.0"));
    assert_eq!(changes[0].after.as_deref(), Some("3.5"));
    let ambiguous = new.replace("1,0,0", "0,0,0");
    assert!(diff_projects(&prj, &prj, Some((old, &ambiguous))).is_err());
}

#[test]
fn unsupported_component_nesting_cannot_hide_a_change() {
    let old = project("<Props/>");
    let new = old.replace(
        "<Props/>",
        r#"<Props/><Component Classname="BuiltIn.Channel" Name="Root.Fan.Output"/>"#,
    );
    assert!(diff_projects(&old, &new, None).is_err());
}
