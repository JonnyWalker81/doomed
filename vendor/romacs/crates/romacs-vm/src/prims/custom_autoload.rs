//! Native Custom declaration metadata, without loading the GNU Custom UI,
//! and the walk of a theme's settings.
use super::*;

defsubr! { name = "custom-autoload", gnu = "custom.el:681", effect = MutatesArgs,
fn custom_autoload(cx, symbol: Value, load: Value; optional noset: Value) {
    cx.custom_autoload_metadata(symbol, load, noset)
}}

defsubr! { name = "custom-add-load", gnu = "custom.el:674", effect = MutatesArgs,
fn custom_add_load(cx, symbol: Value, load: Value) {
    cx.custom_load_metadata(symbol, load, None)
}}

defsubr! { name = "custom-add-option", gnu = "custom.el:648", effect = MutatesArgs,
fn custom_add_option(cx, symbol: Value, option: Value) {
    cx.custom_list_metadata(symbol, option, "custom-options")
}}

/// `custom-push-theme`'s walk of a theme's SETTINGS, each (PROP SYMBOL
/// THEME VALUE), for settings with no index: the last for PROP and
/// SYMBOL, or nil.
fn last_setting(cx: &Leaf<'_>, settings: Value, prop: Value, symbol: Value) -> Out {
    let (mut found, mut tail, mut tortoise, mut steps) = (Value::NIL, settings, settings, 0);
    while let Some((setting, _)) = cx.pair(tail) {
        let (head, rest) = match cx.pair(setting) {
            Some(pair) => pair,
            None if setting == Value::NIL => (Value::NIL, Value::NIL),
            None => return Err(Fault::Wrong("listp", setting)),
        };
        if cx.eq(head, prop) && cx.eq(cx.pair(rest).map_or(Value::NIL, |(second, _)| second), symbol) {
            found = setting;
        }
        (tail, tortoise, steps) = super::fns_equal::for_each_tail_step(cx, tail, tortoise, steps)?;
    }
    if tail != Value::NIL { return Err(Fault::Wrong("listp", tail)); }
    Ok(found)
}

defsubr! { name = "romacs--theme-setting-delete", gnu = "custom.el:962", effect = MutatesArgs,
fn theme_setting_delete(cx, theme: Value, settings: Value, prop: Value, symbol: Value) -> Step {
    // `custom-push-theme''s (delq SETTING SETTINGS), SETTING the last of
    // THEME's SETTINGS for PROP and SYMBOL: the settings left.
    let key = (prop.0, symbol.0);
    let Some((cell, previous)) = cx.vm_mut().theme_entry(theme, settings, key) else {
        let found = last_setting(cx, settings, prop, symbol)?;
        return super::command_twins::handed_to(cx, "delq", &[found, settings]);
    };
    if cell == Value::NIL { return Ok(Step::Done(settings)); }
    let next = cx.pair(cell).map_or(Value::NIL, |(_, rest)| rest);
    let head = if previous == Value::NIL { next } else { cx.setcdr(previous, next)?; settings };
    cx.vm_mut().theme_removed(theme, key, [cell, next, head]);
    Ok(Step::Done(head))
}}

defsubr! { name = "romacs--custom-group-add", gnu = "custom.el:566", effect = MutatesArgs,
fn custom_group_add(cx, group: Value, option: Value, widget: Value) {
    // `custom-add-to-group': (OPTION WIDGET) joins the end of GROUP's
    // members unless a member is `equal' to it. The members, or nil.
    let key = cx.intern("custom-group");
    let members = cx.symbol_property(group, key)?;
    let indexed = cx.vm_mut().group_member(group, members, [option, widget]);
    let entry = cx.cons(widget, Value::NIL);
    let entry = cx.cons(option, entry);
    let (present, last) = match indexed { Some(found) => found, None => group_walk(cx, members, entry)? };
    if present { return Ok(Value::NIL); }
    let cell = cx.cons(entry, Value::NIL);
    let head = if last == Value::NIL { cell } else { cx.setcdr(last, cell)?; members };
    cx.put_symbol_property(group, key, head)?;
    if indexed.is_some() { cx.vm_mut().group_added(group, [head, cell, entry]); }
    Ok(head)
}}

/// GNU's (member ENTRY MEMBERS), and MEMBERS' last cell, for members with
/// no index.
fn group_walk(cx: &Leaf<'_>, members: Value, entry: Value) -> std::result::Result<(bool, Value), Fault> {
    let (mut last, mut tail, mut tortoise, mut steps) = (Value::NIL, members, members, 0);
    while let Some((member, _)) = cx.pair(tail) {
        if super::fns_equal::equal(cx, member, entry)? { return Ok((true, tail)); }
        last = tail;
        (tail, tortoise, steps) = super::fns_equal::for_each_tail_step(cx, tail, tortoise, steps)?;
    }
    if tail != Value::NIL { return Err(Fault::Wrong("listp", members)); }
    Ok((false, last))
}

#[cfg(test)]
mod tests {
    use crate::Vm;
    #[test]
    fn metadata_keeps_load_order_deduplicates_equal_names_and_preserves_value() {
        let mut vm = Vm::new();
        let result = vm.eval_source_raw("(progn (setq sample-option 42) (custom-autoload 'sample-option \"one\") (custom-autoload 'sample-option (copy-sequence \"one\") t) (custom-autoload 'sample-option \"two\" t) (list sample-option (get 'sample-option 'custom-autoload) (get 'sample-option 'custom-loads) (custom-autoload 'sample-option \"two\")))").unwrap();
        assert_eq!(vm.display(result).unwrap(), "(42 noset (\"two\" \"one\") nil)");
    }

    #[test]
    fn option_metadata_preserves_order_values_and_equal_identity() {
        let mut vm = Vm::new();
        vm.set_collection_floor(1);
        let source = "(progn (setq sample-option 42) (custom-add-option 'sample-option '(a)) (custom-add-option 'sample-option '(b)) (list (custom-add-option 'sample-option '(a)) (get 'sample-option 'custom-options) sample-option))";
        assert_eq!(vm.eval_source(source).unwrap().display().unwrap(), "(nil ((b) (a)) 42)");
    }

    /// `custom-push-theme`'s delq of a setting, with an index and without
    /// (a list Custom does not make, its nil member deleted as delq does),
    /// and `custom-add-to-group`'s member and nconc.
    #[test]
    fn theme_settings_and_groups_change_as_custom_changes_them() {
        let mut vm = Vm::new();
        vm.install_lisp_prelude().unwrap();
        let shown = |vm: &mut Vm, source: &str| vm.eval_source(source).unwrap().display().unwrap();
        assert_eq!(shown(&mut vm, "(let ((s (list (list 'theme-face 'a 'user 1) (list 'theme-value 'a 'user 2) (list 'theme-value 'b 'user 3))))
            (list (setq s (romacs--theme-setting-delete 'user s 'theme-value 'a)) (setq s (romacs--theme-setting-delete 'user (cons (list 'theme-value 'c 'user 5) s) 'theme-face 'a))
                  (romacs--theme-setting-delete 'user s 'theme-value 'none) (romacs--theme-setting-delete 'user s 'theme-value 'c)))"),
            "(((theme-face a user 1) (theme-value b user 3)) ((theme-value c user 5) (theme-value b user 3)) ((theme-value c user 5) (theme-value b user 3)) ((theme-value b user 3)))");
        assert_eq!(shown(&mut vm, "(romacs--theme-setting-delete 'other (list '(theme-face a other 1) nil '(theme-value a other 2) '(theme-value a other 4)) 'theme-value 'a)"),
            "((theme-face a other 1) nil (theme-value a other 2))");
        assert_eq!(shown(&mut vm, "(condition-case err (romacs--theme-setting-delete 'other '(junk) 'theme-value 'a) (wrong-type-argument (cdr err)))"), "(listp junk)");
        assert_eq!(shown(&mut vm, "(progn (romacs--custom-group-add 'cg 'a 'custom-face) (romacs--custom-group-add 'cg 'b 'custom-variable)
            (list (romacs--custom-group-add 'cg 'a 'custom-face) (romacs--custom-group-add 'cg 'a 'custom-variable) (get 'cg 'custom-group)))"),
            "(nil ((a custom-face) (b custom-variable) (a custom-variable)) ((a custom-face) (b custom-variable) (a custom-variable)))");
        assert_eq!(shown(&mut vm, "(progn (setcdr (get 'cg 'custom-group) nil) (romacs--custom-group-add 'cg 'b 'custom-variable) (put 'cg2 'custom-group (list (list \"s\" 'w)))
            (list (get 'cg 'custom-group) (romacs--custom-group-add 'cg2 \"s\" 'w) (romacs--custom-group-add 'cg2 'x 'w)))"),
            "(((a custom-face) (b custom-variable)) nil ((\"s\" w) (x w)))");
        assert_eq!(shown(&mut vm, "(progn (put 'cg3 'custom-group (list (list 'a 'w))) (put 'cg4 'custom-group (get 'cg3 'custom-group))
            (romacs--custom-group-add 'cg3 'b 'w) (romacs--custom-group-add 'cg4 'c 'w) (romacs--custom-group-add 'cg3 'd 'w) (get 'cg4 'custom-group))"),
            "((a w) (b w) (c w) (d w))");
        assert_eq!(shown(&mut vm, "(let ((s (list (list 'theme-value 'a 't1 1) (list 'theme-value 'b 't1 2) (list 'theme-value 'c 't1 3))))
            (romacs--theme-setting-delete 't2 s 'theme-value 'c) (romacs--theme-setting-delete 't1 s 'theme-value 'b) (romacs--theme-setting-delete 't2 s 'theme-value 'c))"),
            "((theme-value a t1 1))");
    }
}
