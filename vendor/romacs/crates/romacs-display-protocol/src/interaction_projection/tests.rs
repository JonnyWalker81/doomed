use super::*;

fn presentation() -> PresentationId {
    PresentationId::new(7)
}

fn surface(x: f32, y: f32) -> GeometryPoint<RootSurfaceSpace, LogicalPixels> {
    GeometryPoint::<RootSurfaceSpace, LogicalPixels>::from_px(x, y).expect("a valid surface point")
}

#[test]
fn a_settled_frame_maps_a_surface_point_to_itself() {
    // Nothing is moving, so the pixel under the pointer is exactly the pixel
    // the destination presentation drew there.
    let projection = InteractionProjection::settled(presentation());
    let mapped = projection
        .map(surface(120.0, 48.0))
        .expect("a mapped point");
    assert_eq!(mapped.presentation(), presentation());
    assert_eq!((mapped.x(), mapped.y()), (120.0, 48.0));
}

#[test]
fn the_mapped_point_names_the_presentation_it_belongs_to() {
    // A hit resolved against a different presentation than the one the point
    // was mapped through would be answering about pixels nobody saw.
    let projection = InteractionProjection::settled(presentation());
    assert_eq!(
        projection
            .map(surface(0.0, 0.0))
            .expect("mapped")
            .presentation(),
        presentation()
    );
}
