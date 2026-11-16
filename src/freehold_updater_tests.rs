//! FH-21, the updater's identity. Upstream AniCraft names itself `anicraft` / "AniCraft" in
//! `updates::APP`; Freehold Ani overrides id, name and developer (Photo's rule), so the update prompt
//! names Freehold Ani and an approved-release file (`FREEHOLD_APPROVED_RELEASE`, `app: "freehold-ani"`)
//! is taken as this program's, not refused as another tool's (the gap EffectCraft's first Freehold
//! build had). Written by brandkit.

#[test]
fn the_updater_knows_freehold_ani_by_its_own_id() {
    let app = &crate::updates::APP;
    assert_eq!(app.id, "freehold-ani");
    assert_eq!(app.name, "Freehold Ani");
    assert_eq!(app.developer, "Freehold");
    assert!(app.repo.starts_with("freehold/"), "{}", app.repo);
}
