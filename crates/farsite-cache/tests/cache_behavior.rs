use farsite_cache::{
    CacheError, RecipeMatch, RegionHashCache, RouteCache, normalize_route,
    resolve_target_fingerprint,
};
use farsite_proto::{
    Recipe, RecipeStep, Rect, RegionId, RegionKind, RegionSummary, SemanticNode, SnapshotRef,
    TargetFingerprint,
};

fn node(generation: u64, id: u64, role: &str, name: &str, val: Option<&str>, rid: u64) -> SemanticNode {
    SemanticNode {
        r#ref: SnapshotRef::new(generation, id),
        role: role.into(),
        name: Some(name.into()),
        value: val.map(ToString::to_string),
        states: Vec::new(),
        rect: Rect { x: 0.0, y: 0.0, width: 100.0, height: 30.0 },
        occluded_by: None,
        listeners: Vec::new(),
        region_id: RegionId(rid),
    }
}

fn region(id: u64, kind: RegionKind, label: Option<&str>, count: usize) -> RegionSummary {
    RegionSummary {
        id: RegionId(id),
        kind,
        label: label.map(ToString::to_string),
        interactive_count: count,
        hint: None,
    }
}

#[test]
fn region_hash_cache_ignores_value_changes_and_detects_structural_changes() {
    let mut cache = RegionHashCache::new();
    let nav = (
        region(1, RegionKind::Nav, Some("Primary"), 2),
        vec![node(1, 10, "link", "Home", None, 1), node(1, 11, "link", "Docs", None, 1)],
    );
    let form_v1 = (
        region(2, RegionKind::Form, Some("Login"), 1),
        vec![node(1, 20, "textbox", "Email", Some("a@b.com"), 2)],
    );
    let first = cache.update_and_diff(&[nav.clone(), form_v1]);
    assert_eq!((first.cache_misses, first.cache_hits), (2, 0));

    let form_v2 = (
        region(2, RegionKind::Form, Some("Login"), 1),
        vec![node(2, 20, "textbox", "Email", Some("other@secret.com"), 2)],
    );
    let second = cache.update_and_diff(&[nav.clone(), form_v2]);
    assert_eq!(second.cache_hits, 2);

    let form_v3 = (
        region(2, RegionKind::Form, Some("Login"), 2),
        vec![node(3, 20, "textbox", "Email", None, 2), node(3, 21, "button", "Submit", None, 2)],
    );
    let third = cache.update_and_diff(&[nav, form_v3]);
    assert_eq!(third.unchanged, vec![RegionId(1)]);
    assert_eq!(third.changed, vec![RegionId(2)]);
}

#[test]
fn route_normalization_replaces_numeric_and_uuid_segments() {
    assert_eq!(
        normalize_route("https://shop.test/items/4921/reviews"),
        ("https://shop.test".into(), "/items/:id/reviews".into())
    );
    assert_eq!(
        normalize_route("https://app.test/orders/550e8400-e29b-41d4-a716-446655440000"),
        ("https://app.test".into(), "/orders/:uuid".into())
    );
}

#[test]
fn route_cache_rejects_pii_and_roundtrips_to_disk() {
    let mut cache = RouteCache::new();
    let fp = TargetFingerprint {
        region_kind: RegionKind::Form,
        role: "button".into(),
        name: Some("Save".into()),
    };
    cache
        .upsert_recipe(Recipe {
            version: 1,
            origin: "https://shop.test".into(),
            route_template: "/items/:id/reviews".into(),
            steps: vec![RecipeStep {
                target: fp,
                action: "click".into(),
                param_slot: None,
                expected_url_pattern: None,
            }],
        })
        .unwrap();

    let pii_err = cache.upsert_recipe(Recipe {
        version: 1,
        origin: "https://shop.test".into(),
        route_template: "/profile".into(),
        steps: vec![RecipeStep {
            target: TargetFingerprint {
                region_kind: RegionKind::Form,
                role: "button".into(),
                name: Some("user@private.com".into()),
            },
            action: "click".into(),
            param_slot: None,
            expected_url_pattern: None,
        }],
    });
    assert!(matches!(pii_err, Err(CacheError::PiiRejected(_))));

    let sandbox = farsite_testkit::TestSandbox::new("route-cache");
    let path = sandbox.file("cache.json");
    cache.save(&path).unwrap();
    let reloaded = RouteCache::load(&path).unwrap();
    assert!(reloaded.get_for_url("https://shop.test/items/99999/reviews").is_some());
}

#[test]
fn fingerprint_resolver_matches_unique_target_and_fails_closed_on_drift() {
    let fp = TargetFingerprint {
        region_kind: RegionKind::Form,
        role: "button".into(),
        name: Some("Save".into()),
    };
    let mut regions = vec![(
        region(1, RegionKind::Form, None, 1),
        vec![node(3, 42, "button", "Save", None, 1)],
    )];
    assert_eq!(
        resolve_target_fingerprint(&regions, &fp),
        RecipeMatch::Matched(SnapshotRef::new(3, 42))
    );

    regions[0].1[0].name = Some("Delete".into());
    assert!(matches!(
        resolve_target_fingerprint(&regions, &fp),
        RecipeMatch::FallbackRequired { .. }
    ));
}
