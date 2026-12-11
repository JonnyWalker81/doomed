//! A `(tree ...)` display spec (`src/prim/leaf/display_elements/stretch.rs`):
//! on a window-system frame its text is one placeholder stretch carrying
//! the connector, its faces' foregrounds resolved in the window, an
//! overlay's spec over the text's; with no window system the text shows.
//! A `(space ... :rule STYLE)` is a stretch of its own width carrying its rule.
use romacs_layout_input::{RuleStyle, Stretch, StretchWidth, TreeConnector, TreeNodeKind};
use romacs_vm::Vm;

struct Display;

impl romacs_vm::DisplayHost for Display {
    fn window_system(&self) -> &'static str { "pgtk" }
    fn display_name(&self) -> String { String::new() }
    fn list_fonts(&mut self, _: &romacs_vm::FontQuery) -> Vec<romacs_vm::FontEntity> { vec![] }
    fn font_families(&mut self) -> Vec<String> { vec![] }
    fn open_font(&mut self, _: &romacs_vm::FontEntity, _: i64) -> Option<romacs_vm::OpenedFont> { None }
    fn char_font(&mut self, _: &romacs_vm::FaceFont, _: char) -> Option<(romacs_vm::OpenedFont, u32)> { None }
}

const FACES: &str = r##"(progn (defface tree-rail '((t :foreground "#102030")) "Rail.")
                               (defface tree-node '((t :foreground "#a0b0c0")) "Node."))"##;

const ROW: &str = r#"(with-current-buffer (window-buffer (selected-window))
  (insert (propertize "├─○" 'display '(tree :width 30 :step 12 :lane 1 :parent 0 :cont t :rails 5
                                         :node ring :rail-face tree-rail :node-face tree-node))
          "x\n"))"#;

fn gui() -> Vm {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.set_frame_geometry(800, 600, 20, 10).unwrap();
    vm.set_display_host(Some(Box::new(Display)));
    assert!(vm.open_display());
    vm.eval_source(FACES).unwrap();
    vm
}

fn stretches(vm: &mut Vm) -> (String, Vec<Stretch>) {
    let snapshot = vm.frame_snapshot(800, 600).unwrap().windows[0].snapshot.clone();
    (snapshot.text.utf8, snapshot.stretches)
}

#[test]
fn a_tree_spec_is_a_stretch_carrying_its_connector() {
    let mut vm = gui();
    vm.eval_source(ROW).unwrap();
    let (text, stretches) = stretches(&mut vm);
    assert!(text.starts_with(" x\n"), "{text:?}");
    let default = stretches[0].tree.map(|t| t.active_color);
    assert_eq!(stretches, vec![Stretch { byte: 0, width: StretchWidth::Width { width: 30, zero_ok: false }, tree: Some(TreeConnector {
        step_px: 12, lane: 1, parent: Some(0), cont: true, child: false, rails: 0b101, active_rails: 0, active_branch: false,
        node: TreeNodeKind::Ring, rail_color: [0x10, 0x20, 0x30], active_color: default.unwrap_or_default(), node_color: [0xa0, 0xb0, 0xc0] }), rule: None }]);
}

#[test]
fn an_overlays_tree_lights_the_path_over_the_texts() {
    let mut vm = gui();
    vm.eval_source(ROW).unwrap();
    vm.eval_source(r"(with-current-buffer (window-buffer (selected-window))
      (overlay-put (make-overlay 1 4) 'display '(tree :width 30 :lane 1 :parent 0 :rails 5 :active-rails 1 :active t :node filled :active-face tree-node)))").unwrap();
    let (_, stretches) = stretches(&mut vm);
    let tree = stretches[0].tree.unwrap();
    assert_eq!((tree.rails, tree.active_rails, tree.active_branch, tree.node, tree.cont), (0b101, 1, true, TreeNodeKind::Filled, false));
    assert_eq!(tree.active_color, [0xa0, 0xb0, 0xc0]);
}

#[test]
fn without_a_window_system_the_text_shows() {
    let mut vm = Vm::new();
    vm.install_lisp_prelude().unwrap();
    vm.eval_source(FACES).unwrap();
    vm.eval_source(ROW).unwrap();
    let snapshot = vm.display_snapshot(640, 480).unwrap();
    assert!(snapshot.text.utf8.starts_with("├─○x"), "{:?}", snapshot.text.utf8);
    assert!(snapshot.stretches.is_empty());
}

#[test]
fn a_ruled_space_is_a_stretch_carrying_its_rule() {
    let mut vm = gui();
    vm.eval_source(r#"(with-current-buffer (window-buffer (selected-window))
      (insert (propertize " " 'display '(space :width 4 :rule hairline)) "a"
              (propertize " " 'display '(space :align-to 30 :rule double)) "b"
              (propertize " " 'display '(space :width 2 :rule t)) "c"
              (propertize " " 'display '(space :width 2 :rule dashed))
              (propertize " " 'display '(space :width 2 :rule accent))
              (propertize " " 'display '(space :width 1 :rule rail))
              (propertize " " 'display '(space :width 2 :rule bogus))
              (propertize " " 'display '(space :width 2)) "\n"))"#).unwrap();
    let (_, stretches) = stretches(&mut vm);
    let rules: Vec<_> = stretches.iter().map(|s| (s.width, s.rule)).collect();
    let cols = |n: i64| StretchWidth::Width { width: n * 10, zero_ok: true };
    assert_eq!(rules, vec![
        (cols(4), Some(RuleStyle::Hairline)),
        (StretchWidth::AlignTo(300), Some(RuleStyle::Double)),
        (cols(2), Some(RuleStyle::Hairline)),
        (cols(2), Some(RuleStyle::Dashed)),
        (cols(2), Some(RuleStyle::Accent)),
        (cols(1), Some(RuleStyle::Rail)),
        (cols(2), None),
        (cols(2), None),
    ]);
    assert!(stretches.iter().all(|s| s.tree.is_none()));
}
