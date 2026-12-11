use crate::font::FontCatalogGeneration;

#[test]
fn font_catalog_generation_never_uses_the_uninitialized_wire_value() {
    let initial = FontCatalogGeneration::default();
    assert_ne!(initial.get(), 0);
    assert_ne!(initial.next().get(), 0);
}

#[test]
fn font_catalog_generation_advances_and_wraps_to_initial() {
    let initial = FontCatalogGeneration::default();
    assert_eq!(initial.next().get(), initial.get() + 1);
    assert_eq!(FontCatalogGeneration::from_raw(u64::MAX).next(), initial);
}
