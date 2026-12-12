//! The compiler's unit: a form as the compiler's own tree (`Form`), or as the
//! Lisp datum the reader or a macro made (`Value`), compiled where it is
//! without converting it first. A `Value` node lives only while a compiler
//! builder is open, which holds collection (`Vm::function`), so it neither
//! moves nor is freed under the compiler.
use super::*;
use crate::data::Object;

#[derive(Clone, Copy)]
pub(crate) enum Node<'a> {
    F(&'a Form),
    V(Value),
}

/// The longest list a node walk reads; a longer or circular one is no list
/// here (§5: `datum_form` no longer stands in front of the compiler).
const LENGTH: usize = 1 << 22;

impl<'a> From<&'a Form> for Node<'a> {
    fn from(form: &'a Form) -> Self {
        Node::F(form)
    }
}

/// What a datum call of a head `expand.rs' rewrites compiles to.
enum Rewrite {
    Done(usize),
    Tree,
    Call,
}

/// FORMS as nodes.
pub(crate) fn form_nodes(forms: &[Form]) -> Vec<Node<'_>> {
    forms.iter().map(Node::F).collect()
}

impl Vm {
    /// NODE's elements when it is a proper list (nil is the empty one), as
    /// `Form::list` reads a form.
    pub(crate) fn node_items<'a>(&self, node: Node<'a>) -> Result<Vec<Node<'a>>> {
        match node {
            Node::F(form) => Ok(form.list()?.iter().map(Node::F).collect()),
            Node::V(value) => self.value_items(value).map(|items| items.into_iter().map(Node::V).collect()).ok_or_else(|| "list required".into()),
        }
    }
    /// VALUE's elements when it is a proper list of bounded length.
    pub(crate) fn value_items(&self, value: Value) -> Option<Vec<Value>> {
        let mut items = vec![];
        let mut tail = value;
        while let Some((item, next)) = self.cons_pair_if(tail) {
            if items.len() == LENGTH {
                return None;
            }
            items.push(item);
            tail = next;
        }
        (tail == Value::NIL).then_some(items)
    }
    /// NODE as a variable's name, spelled as `datum_form` spells a symbol.
    pub(crate) fn node_name(&self, node: Node<'_>) -> Result<Name> {
        match node {
            Node::F(form) => form.name(),
            Node::V(value) => match self.value_symbol(value) {
                Some(Ok(name)) => Ok(Name::Source(name.to_owned())),
                Some(Err(id)) => Ok(Name::Generated(id)),
                None => Err("symbol required".into()),
            },
        }
    }
    /// VALUE's spelling when it is a symbol the reader can name, or its
    /// generated identity; None for a non-symbol.
    fn value_symbol(&self, value: Value) -> Option<std::result::Result<&str, GeneratedName>> {
        if value == Value::NIL {
            return Some(Ok("nil"));
        }
        if value == Value::TRUE {
            return Some(Ok("t"));
        }
        let slot = value.index_if(7)?.checked_sub(1)?;
        Some(match self.generated_slots.get(&slot) {
            Some(&id) => Err(id),
            None => Ok(self.symbol_names[slot].as_str()),
        })
    }
    /// NODE's spelling when it is a named symbol (`Form::Sym`).
    pub(crate) fn node_sym<'a>(&'a self, node: Node<'a>) -> Option<&'a str> {
        match node {
            Node::F(Form::Sym(name)) => Some(name),
            Node::F(_) => None,
            Node::V(value) => self.value_symbol(value)?.ok(),
        }
    }
    /// Whether NODE is the symbol spelled NAME.
    pub(crate) fn node_is(&self, node: Node<'_>, name: &str) -> bool {
        self.node_sym(node) == Some(name)
    }
    /// Whether NODE is a list whose head is the symbol spelled NAME.
    pub(crate) fn node_head_is(&self, node: Node<'_>, name: &str) -> bool {
        match node {
            Node::F(Form::List(items) | Form::Dotted(items, _)) => matches!(items.first(), Some(Form::Sym(s)) if s == name),
            Node::F(_) => false,
            Node::V(value) => self.cons_pair_if(value).is_some_and(|(head, _)| self.node_is(Node::V(head), name)),
        }
    }
    /// Whether NODE is a string constant (`form_is_string`).
    pub(crate) fn node_is_string(&self, node: Node<'_>) -> bool {
        match node {
            Node::F(form) => self.form_is_string(form),
            Node::V(value) => self.str_view(value).is_some(),
        }
    }
    /// NODE as the compiler's tree: a `Value` converted as an expansion is
    /// (its objects carried as they are). For the forms the compiler builds
    /// around a node, and for the shapes only the tree compiler handles.
    pub(crate) fn node_form(&self, node: Node<'_>) -> Result<Form> {
        match node {
            Node::F(form) => Ok(form.clone()),
            Node::V(value) => self.expansion_form(value, 0),
        }
    }
    /// NODE's value as a quoted constant: the datum itself, as GNU's `quote'
    /// returns it, or a tree's literal.
    pub(crate) fn node_literal(&mut self, node: Node<'_>) -> Result<Value> {
        match node {
            Node::F(form) => self.literal(form),
            Node::V(value) => Ok(value),
        }
    }
    /// NODES' values as one list.
    pub(crate) fn node_list_literal(&mut self, nodes: &[Node<'_>]) -> Result<Value> {
        let values = nodes.iter().map(|&node| self.node_literal(node)).collect::<Result<Vec<_>>>()?;
        Ok(self.list_value(&values))
    }
}

impl Vm {
    /// NODE's generated identity when it is a compiler-made symbol.
    fn node_generated(&self, node: Node<'_>) -> Option<GeneratedName> {
        match node {
            Node::F(Form::Generated(id)) => Some(*id),
            Node::F(_) => None,
            Node::V(value) => self.value_symbol(value)?.err(),
        }
    }
    /// Whether NODE is a number constant.
    fn node_is_number(&self, node: Node<'_>) -> bool {
        match node {
            Node::F(form) => matches!(form, Form::Int(_) | Form::Float(_)),
            Node::V(value) => value.tag() == 1 || matches!(self.object_if(value), Some(Object::Float(_))),
        }
    }
    /// The tree form of the list WHOLE, for a shape only the tree compiler
    /// handles: compiled from its tree, converted once if it is a datum.
    pub(crate) fn expr_converted(&mut self, b: &mut Builder, whole: Node<'_>) -> Result<usize> {
        match whole {
            Node::F(form) => self.expr_unexpanded(b, form),
            Node::V(_) => {
                let form = self.node_form(whole)?;
                self.expr(b, &form)
            }
        }
    }
    pub(crate) fn expr_node(&mut self, b: &mut Builder, node: Node<'_>) -> Result<usize> {
        match node {
            Node::F(form) => self.expr(b, form),
            Node::V(value) => self.expr_value(b, value),
        }
    }
    pub(crate) fn progn_nodes(&mut self, b: &mut Builder, forms: &[Node<'_>]) -> Result<usize> {
        let mut out = b.reg();
        b.emit(Op::Const(out, Value::NIL));
        for &f in forms {
            out = self.expr_node(b, f)?;
        }
        Ok(out)
    }
    /// A datum compiled as `expr` compiles its tree. Expanded where it is: a
    /// macro gets its arguments as they are and its expansion compiles as a
    /// datum in turn. The regimes that defer or interpret (`expr_inner`),
    /// and the shapes only the tree compiler handles, convert that node.
    pub(crate) fn expr_value(&mut self, b: &mut Builder, value: Value) -> Result<usize> {
        if !eval_depth::native_stack_room() {
            return Err("native stack exhausted while compiling Lisp".into());
        }
        if self.mutator.strict_root || self.mutator.defer_expansion_errors {
            return self.expr_converted(b, Node::V(value));
        }
        let Some((head, args)) = self.cons_pair_if(value) else {
            return self.expr_atom(b, value);
        };
        // `eval-after-load' takes its compiler macro's rewrite in the tree
        // compiler (`Vm::eager_eval_after_load').
        if self.node_is(Node::V(head), "save-match-data") || self.node_is(Node::V(head), "eval-after-load") {
            return self.expr_converted(b, Node::V(value));
        }
        if let Some(head_slot) = head.index_if(7).and_then(|slot| slot.checked_sub(1)) {
            // REENTRY(call_macro, held): an open compiler builder holds collection
            if let Some((slot, function)) = self.call_macro(head_slot)? {
                let Some(arguments) = self.value_items(args) else {
                    return self.expr_converted(b, Node::V(value));
                };
                if head_slot == self.known_slot(Known::Backquote) && self.standard_backquote(function) {
                    return self.expr_converted(b, Node::V(value));
                }
                // REENTRY(run_expander, held): an open compiler builder holds collection
                let expanded = self.run_expander(slot, function, &arguments)?;
                self.collect_expanded(expanded)?;
                return self.expr_value(b, expanded);
            }
        }
        let Some(items) = self.value_items(value) else {
            return self.expr_converted(b, Node::V(value));
        };
        let items: Vec<Node<'_>> = items.into_iter().map(Node::V).collect();
        self.expr_call(b, Node::V(value), &items)
    }
    /// An atom datum: a constant, or a variable's value.
    fn expr_atom(&mut self, b: &mut Builder, value: Value) -> Result<usize> {
        match self.value_symbol(value) {
            Some(Ok("nil" | "t")) => {
                let r = b.reg();
                b.emit(Op::Const(r, value));
                Ok(r)
            }
            Some(Ok(name)) if name.starts_with(':') => {
                let name = name.to_owned();
                let keyword = self.intern(&name);
                let r = b.reg();
                b.emit(Op::Const(r, keyword));
                Ok(r)
            }
            Some(Ok(name)) => {
                let name = name.to_owned();
                Ok(self.lookup(b, &name))
            }
            Some(Err(id)) => self.expr_unexpanded(b, &Form::Generated(id)),
            // GNU eval_sub: anything else evaluates to itself.
            None => {
                let r = b.reg();
                b.emit(Op::Const(r, value));
                Ok(r)
            }
        }
    }
}

impl Vm {
    /// A call form WHOLE, a proper list of ITEMS, its expansion done:
    /// `expr_unexpanded`'s list case, for a tree's form and a datum alike.
    pub(crate) fn expr_call(&mut self, b: &mut Builder, whole: Node<'_>, items: &[Node<'_>]) -> Result<usize> {
        // A datum headed by a form `expand.rs' rewrites is lowered here as
        // that rewrite would compile, or goes through the tree rewrite.
        if let Node::V(_) = whole
            && let Some(head) = self.node_sym(items[0]).filter(|&head| expand::rewrites(head))
        {
            let head = head.to_owned();
            match self.datum_rewrite(b, &head, &items[1..])? {
                Rewrite::Done(r) => return Ok(r),
                Rewrite::Tree => return self.expr_converted(b, whole),
                Rewrite::Call => {}
            }
        }
        let head = match self.node_sym(items[0]) {
            Some(head) => head.to_owned(),
            None => {
                if let Some(id) = self.node_generated(items[0]) {
                    return self.generated_call(b, id, &items[1..]);
                }
                // A lambda or function object in head position, or an
                // invalid head: the tree compiler's rewrites.
                return self.expr_converted(b, whole);
            }
        };
        let head = head.as_str();
        let rest = &items[1..];
        // The tree's own slice, for the shapes only the tree compiler handles.
        let tree = match whole { Node::F(Form::List(a)) => Some(&a[1..]), _ => None };
        // GNU eval_sub dispatches on the head's function: a symbol
        // whose function is, through aliases, a special form is
        // that form, as byte-run.el's `inline' is `progn'.
        if prim::prims::special_forms::special_form_min(head).is_none()
            && let Some(form) = self.special_form_alias(head)
        {
            let mut aliased = vec![Form::Sym(form)];
            for &item in rest {
                aliased.push(self.node_form(item)?);
            }
            return self.expr(b, &Form::List(aliased));
        }
        match head {
            "save-excursion" => self.save_excursion(b, rest),
            "save-restriction" => self.save_restriction(b, rest),
            "progn" => self.progn_nodes(b, rest),
            "catch" if !rest.is_empty() => {
                let tag = self.expr_node(b, rest[0])?;
                let dest = b.reg();
                let handler = b.emit(Op::Catch(dest, tag, 0));
                let value = self.progn_nodes(b, &rest[1..])?;
                b.emit(Op::Move(dest, value));
                b.emit(Op::PopHandlers(1));
                b.code[handler] = Op::Catch(dest, tag, b.code.len());
                Ok(dest)
            }
            "unwind-protect" if !rest.is_empty() => {
                let dest = b.reg();
                let protect = b.emit(Op::Protect(dest, 0, 0));
                let value = self.expr_node(b, rest[0])?;
                b.emit(Op::LeaveProtect(value));
                let cleanup = b.code.len();
                self.progn_nodes(b, &rest[1..])?;
                b.emit(Op::ResumeExit);
                b.code[protect] = Op::Protect(dest, cleanup, b.code.len());
                Ok(dest)
            }
            "quote" if rest.len() == 1 => {
                let value = self.node_literal(rest[0])?;
                let r = b.reg();
                b.emit(Op::Const(r, value));
                Ok(r)
            }
            "lambda" if rest.len() >= 2 => match whole {
                Node::F(Form::List(a)) => self.closure(b, &a[1], &a[2..], false, false),
                _ => self.closure_node(b, rest[0], &rest[1..]),
            },
            "function" if rest.len() == 1 => {
                if self.node_list_head_is(rest[0], "lambda") {
                    let parts = self.node_items(rest[0])?;
                    if parts.len() < 2 {
                        return Err("lambda needs an argument list".into());
                    }
                    if let Node::F(Form::List(parts)) = rest[0] {
                        return self.closure(b, &parts[1], &parts[2..], false, false);
                    }
                    return self.closure_node(b, parts[1], &parts[2..]);
                }
                let value = self.node_literal(rest[0])?;
                let r = b.reg();
                b.emit(Op::Const(r, value));
                Ok(r)
            }
            "interactive" => self.expr(b, &Form::Sym("nil".into())),
            "if" if rest.len() >= 2 => {
                let cond = self.expr_node(b, rest[0])?;
                let no = b.emit(Op::Unless(cond, 0));
                let r = b.reg();
                let yes = self.expr_node(b, rest[1])?;
                b.emit(Op::Move(r, yes));
                let end = b.emit(Op::Jump(0));
                b.code[no] = Op::Unless(cond, b.code.len());
                let other = self.progn_nodes(b, &rest[2..])?;
                b.emit(Op::Move(r, other));
                b.code[end] = Op::Jump(b.code.len());
                Ok(r)
            }
            "while" if !rest.is_empty() => {
                let start = b.code.len();
                let cond = self.expr_node(b, rest[0])?;
                let end = b.emit(Op::Unless(cond, 0));
                self.progn_nodes(b, &rest[1..])?;
                b.emit(Op::Jump(start));
                b.code[end] = Op::Unless(cond, b.code.len());
                let r = b.reg();
                b.emit(Op::Const(r, Value::NIL));
                Ok(r)
            }
            "setq" => {
                match tree {
                    Some(tree) => if let Some(form) = let_forms::malformed_setq(tree) {
                        return self.expr(b, &form);
                    },
                    None => if !self.setq_well_formed(rest) {
                        return self.expr_converted(b, whole);
                    },
                }
                let mut r = b.reg();
                b.emit(Op::Const(r, Value::NIL));
                for pair in rest.chunks_exact(2) {
                    let name = self.node_name(pair[0])?;
                    if matches!(name.source(), Some("nil" | "t")) {
                        return Err("cannot set a constant".into());
                    }
                    r = self.expr_node(b, pair[1])?;
                    self.set_variable(b, &name, r)?;
                }
                Ok(r)
            }
            "romacs--map-list" if rest.len() >= 4 => self.map_list(b, rest),
            "let" | "let*" if !rest.is_empty() => {
                match tree {
                    Some(tree) => if let Some(form) = let_forms::malformed_let(head == "let*", &tree[0]) {
                        return self.expr(b, &form);
                    },
                    None => if !self.varlist_well_formed(rest[0]) {
                        return self.expr_converted(b, whole);
                    },
                }
                self.let_form(b, head == "let*", rest)
            }
            _ => match tree {
                Some(tree) => self.expr_tree_call(b, head, tree),
                None if matches!(head, "defvar" | "defconst") => match self.defvar_node(b, head, rest)? {
                    Some(r) => Ok(r),
                    None => self.expr_converted(b, whole),
                },
                None if Self::tree_only(head) => self.expr_converted(b, whole),
                None => self.expr_plain_call(b, head, rest),
            },
        }
    }
    /// Set the variable NAME to register VALUE, as `setq' does: its lexical
    /// binding, else its global value.
    pub(crate) fn set_variable(&mut self, b: &mut Builder, name: &Name, value: usize) -> Result<()> {
        if let Some(&v) = b.env.get(name) {
            self.write_binding(b, name, v, value);
        } else {
            let slot = match *name {
                Name::Source(ref source) => self.slot(source),
                Name::Generated(id) => self.generated_symbol(id).index(7)? - 1,
            };
            b.emit(Op::SetGlobal(slot, value));
        }
        Ok(())
    }
    /// Heads whose forms only the tree compiler handles: definitions, which
    /// lower to built trees, and `condition-case'.
    fn tree_only(head: &str) -> bool {
        matches!(head, "defvar-local" | "defcustom" | "defgroup" | "defvar-keymap" | "defvar" | "defconst"
            | "define-obsolete-function-alias" | "defun" | "defmacro" | "condition-case")
            || prim::prims::special_forms::special_form_min(head).is_some()
    }
    /// Whether NODE is a proper list headed by the symbol spelled NAME, as a
    /// tree's `Form::List' (not a dotted one) is.
    pub(crate) fn node_list_head_is(&self, node: Node<'_>, name: &str) -> bool {
        match node {
            Node::F(Form::List(items)) => matches!(items.first(), Some(Form::Sym(s)) if s == name),
            Node::F(_) => false,
            Node::V(_) => self.node_head_is(node, name),
        }
    }
    /// Whether a datum `setq''s ARGS pair bindable symbols with value forms,
    /// so none of `let_forms::malformed_setq''s signals applies.
    fn setq_well_formed(&self, args: &[Node<'_>]) -> bool {
        args.len() % 2 == 0 && args.chunks_exact(2).all(|pair| self.node_bindable(pair[0]))
    }
    /// Whether NODE is a symbol that may be bound or set.
    fn node_bindable(&self, node: Node<'_>) -> bool {
        match node {
            Node::F(Form::Generated(_)) => true,
            _ => match self.node_name(node) {
                Ok(Name::Generated(_)) => true,
                Ok(Name::Source(name)) => name != "nil" && name != "t" && !name.starts_with(':'),
                Err(_) => false,
            },
        }
    }
    /// `let_forms::well_formed_varlist' for a datum.
    fn varlist_well_formed(&self, varlist: Node<'_>) -> bool {
        let Ok(elts) = self.node_items(varlist) else { return false };
        elts.into_iter().all(|elt| match elt {
            Node::V(value) if self.cons_pair_if(value).is_some() => {
                matches!(self.value_items(value), Some(binding) if matches!(binding.len(), 1 | 2) && self.node_bindable(Node::V(binding[0])))
            }
            other => self.node_bindable(other),
        })
    }
}

impl Vm {
    /// The tree-only heads of a tree's call form (`expr_call`), and its
    /// special-form arity errors, before it compiles as a plain call.
    fn expr_tree_call(&mut self, b: &mut Builder, head: &str, rest: &[Form]) -> Result<usize> {
        match head {
            "condition-case" if rest.len() >= 2 => match let_forms::malformed_condition_case(&rest[0], &rest[2..]) {
                Some(form) => self.expr(b, &form),
                None => self.condition_case(b, rest),
            },
            "defvar-local" | "defcustom" | "defgroup" | "defvar-keymap" => self.variable_definition(b, head, rest),
            "defvar" | "defconst" if !rest.is_empty() && rest.len() <= 3 => {
                // eval_sub's minimum arity, then Fdefconst's CHECK_SYMBOL.
                if head == "defconst" && rest.len() < 2 {
                    return self.expr(b, &let_forms::signal("wrong-number-of-arguments", vec![Form::Sym("defconst".into()), Form::Int(1)]));
                }
                if let Some(form) = let_forms::malformed_definition(&rest[0]) {
                    return self.expr(b, &form);
                }
                let name = rest[0].sym()?;
                if matches!(name, "nil" | "t") {
                    return Err("cannot declare a constant".into());
                }
                let slot = self.slot(name);
                if rest.len() > 1 {
                    self.mutator.pending_specials.insert(name.into());
                    let quote = |form: &Form| Form::List(vec![Form::Sym("quote".into()), form.clone()]);
                    let doc = quote(rest.get(2).unwrap_or(&Form::Sym("nil".into())));
                    if head == "defconst" {
                        // eval.c Fdefconst: the value first, then Fdefconst_1.
                        let define = Form::List(vec![Form::Sym("defconst-1".into()), quote(&rest[0]), rest[1].clone(), doc]);
                        self.expr(b, &define)?;
                    } else {
                        // eval.c defvar: declared before the value, for self-references.
                        let declare = Form::List(vec![Form::Sym("internal--define-uninitialized-variable".into()), quote(&rest[0]), doc]);
                        self.expr(b, &declare)?;
                        let lowered = Form::List(vec![
                            Form::Sym("if".into()),
                            Form::List(vec![
                                Form::Sym("#:vm2-defvar-boundp".into()),
                                Form::List(vec![
                                    Form::Sym("quote".into()),
                                    rest[0].clone(),
                                ]),
                            ]),
                            Form::Sym("nil".into()),
                            Form::List(vec![
                                Form::Sym("#:vm2-defvar-set-default".into()),
                                Form::List(vec![Form::Sym("quote".into()), rest[0].clone()]),
                                rest[1].clone(),
                            ]),
                        ]);
                        self.expr(b, &lowered)?;
                    }
                } else {
                    b.local_specials.insert(name.into());
                    // GNU Fdefvar (eval.c:944) adds the name to the
                    // interpreter environment it is evaluated in; a
                    // loading file's own one is kept for its rest
                    // (readevalloop binds it once): declared where
                    // evaluation reaches it in a load form, outside
                    // any lexical binding or function body.
                    if b.file_level && b.env.is_empty() {
                        let call = Form::List(vec![Form::Sym("#:vm2-defvar-file-local".into()),
                                                   Form::List(vec![Form::Sym("quote".into()), rest[0].clone()])]);
                        self.expr(b, &call)?;
                    }
                }
                let r = b.reg();
                b.emit(Op::Const(r, Value::reference(slot + 1, 7)));
                Ok(r)
            }
            "define-obsolete-function-alias" if (3..=4).contains(&rest.len()) => {
                let alias = Form::List(vec![Form::Sym("defalias".into()), rest[0].clone(), rest[1].clone(), rest.get(3).cloned().unwrap_or(Form::Sym("nil".into()))]);
                let obsolete = Form::List(vec![Form::Sym("make-obsolete".into()), rest[0].clone(), rest[1].clone(), rest[2].clone()]);
                self.progn(b, &[alias, obsolete])
            }
            "defun" | "defmacro" if rest.len() >= 3 => {
                let name = rest[0].sym()?;
                let slot = self.slot(name);
                let closure = if head == "defmacro" {
                    self.lambda(b, rest[1].list()?, &form_nodes(self.macro_body(&rest[2..])))?
                } else {
                    self.closure(b, &rest[1], &rest[2..], true, false)?
                };
                b.emit(if head == "defmacro" {
                    Op::DefineMacro(slot, closure)
                } else {
                    Op::Define(slot, closure)
                });
                let r = b.reg();
                b.emit(Op::Const(r, Value::reference(slot + 1, 7)));
                Ok(r)
            }
            _ => {
                // eval_sub: a special form given too few arguments
                // (or, for quote and function, too many).
                if prim::prims::special_forms::special_form_min(head).is_some() {
                    // Fdefvar and Fdefconst refuse a fourth argument themselves.
                    if matches!(head, "defvar" | "defconst") && rest.len() > 3 {
                        let signal = let_forms::malformed_definition(&rest[0])
                            .unwrap_or_else(|| let_forms::signal("error", vec![Form::String("Too many arguments".into())]));
                        return self.expr(b, &signal);
                    }
                    let data = vec![Form::Sym(head.into()), Form::Int(rest.len() as i64)];
                    return self.expr(b, &let_forms::signal("wrong-number-of-arguments", data));
                }
                if matches!(head, "lambda" | "defun") {
                    return Err(format!("invalid or unsupported {head}"));
                }
                let nodes: Vec<Node<'_>> = rest.iter().map(Node::F).collect();
                self.expr_plain_call(b, head, &nodes)
            }
        }
    }
    /// A call of the function named HEAD on REST's values.
    fn expr_plain_call(&mut self, b: &mut Builder, head: &str, rest: &[Node<'_>]) -> Result<usize> {
        if matches!(head, "lambda" | "defun") {
            return Err(format!("invalid or unsupported {head}"));
        }
        let (target, args) = if head == "funcall" {
            if rest.is_empty() {
                return Err("funcall needs a function".into());
            }
            (Some(self.expr_node(b, rest[0])?), &rest[1..])
        } else {
            (None, rest)
        };
        // GNU compiles these calls to a byte code that never reads
        // the function cell; so does Romacs (sealed.rs, VM2-SEALED1).
        // byte-opt.el's `byte-optimize-plus' and its siblings:
        // (OP x y z) of arguments it cannot fold is (OP (OP x y) z),
        // two byte codes.
        if target.is_none() && args.len() == 3 && matches!(head, "+" | "-" | "*" | "min" | "max")
            && sealed::target(head, 2).is_some()
            && !args.iter().any(|&a| self.node_is_number(a))
        {
            let inner = Form::List(vec![Form::Sym(head.into()), self.node_form(args[0])?, self.node_form(args[1])?]);
            return self.expr(b, &Form::List(vec![Form::Sym(head.into()), inner, self.node_form(args[2])?]));
        }
        let sealed = target.is_none() && sealed::target(head, args.len()).is_some();
        if target.is_none() && !sealed {
            let slot = self.slot(head);
            // Non-eager Lisp bodies may name a macro before its
            // defining file is loaded. Keep that entire form
            // unevaluated until reached, not just its arguments.
            if self.mutator.defer_expansion_errors && self.function_void(slot)
                && self.mutator.reached_head.take_if(|reached| reached == head).is_none()
            {
                return Err(format!("defer unresolved function {head}"));
            }
        }
        // Eager bodies too: a head void or autoloaded now may be a macro when reached.
        let late_macro = if target.is_none() && !sealed && !self.mutator.defer_expansion_errors
            && self.names.get(head).is_none_or(|&slot| self.function_late(slot))
        {
            let slot = self.slot(head);
            let nodes: Vec<Form> = args.iter().map(|&a| self.node_form(a)).collect::<Result<_>>()?;
            let form = Form::List(std::iter::once(Form::Sym(head.into())).chain(nodes).collect());
            Some(self.late_macro_guard(b, slot, &form)?)
        } else {
            None
        };
        // GNU's loader is its interpreter: a top-level or deferred
        // form whose head has no function when compiled (a macro
        // from a file not yet loaded) names that head, not an
        // argument, when it fails. A call compiled inside a
        // function keeps the byte code's order (VM2-BCALL1).
        // Emitted as ops, never as a form: the cell is read by the
        // sealed `symbol-function' primitive, and a void cell takes
        // the call itself at once, with no arguments, so that
        // `direct_generic' raises its (void-function HEAD) before
        // any argument runs. No name is read and no constant but
        // the head's symbol is needed (the source cache spells it).
        let loader_guard = if target.is_none() && !sealed && b.loader_order
            && self.names.get(head).is_none_or(|&slot| self.function_void(slot))
        {
            let slot = self.slot(head);
            Some(self.void_cell_guard(b, slot))
        } else {
            None
        };
        // Reserve consecutive argument registers before compiling nested calls.
        let start = b.next;
        b.next += args.len();
        let oclosure = head == "oclosure--fix-type" && args.len() == 2
            && self.node_list_head_is(args[0], "ignore");
        for (i, &f) in args.iter().enumerate() {
            let r = if oclosure && i == 1 { self.oclosure_node(b, f)? } else { self.expr_node(b, f)? };
            b.emit(Op::Move(start + i, r));
        }
        let r = b.reg();
        if let Some(f) = target {
            b.emit(Op::Call(r, f, start, args.len()));
        } else if sealed {
            b.emit(Op::Sealed(r, self.slot(head), start, args.len()));
        } else {
            // GNU's Bcall (bytecode.c): the arguments first, then the
            // function cell.
            let slot = self.slot(head);
            b.emit(Op::Direct(r, slot, start, args.len()));
        }
        if let Some(after) = loader_guard {
            b.code[after] = Op::Jump(b.code.len());
        }
        Ok(match late_macro {
            Some(guard) => Self::late_macro_join(b, guard, r),
            None => r,
        })
    }
    /// The call of HEAD's function on the values in registers ARGS, as
    /// `expr_plain_call' emits a call of a defined function.
    pub(crate) fn call_registers(&mut self, b: &mut Builder, head: &str, args: &[usize]) -> usize {
        let sealed = sealed::target(head, args.len()).is_some();
        let loader_guard = if !sealed && b.loader_order && self.names.get(head).is_none_or(|&slot| self.function_void(slot)) {
            let slot = self.slot(head);
            Some(self.void_cell_guard(b, slot))
        } else {
            None
        };
        let start = b.next;
        b.next += args.len();
        for (i, &arg) in args.iter().enumerate() {
            b.emit(Op::Move(start + i, arg));
        }
        let r = b.reg();
        let slot = self.slot(head);
        if sealed {
            b.emit(Op::Sealed(r, slot, start, args.len()));
        } else {
            b.emit(Op::Direct(r, slot, start, args.len()));
        }
        if let Some(after) = loader_guard {
            b.code[after] = Op::Jump(b.code.len());
        }
        r
    }
    fn constant(b: &mut Builder, value: Value) -> usize {
        let r = b.reg();
        b.emit(Op::Const(r, value));
        r
    }
    /// A datum call of HEAD, a head `expand.rs' rewrites, on ARGS: the
    /// rewrite's code for `and', `or', `cond', `prog1' and `prog2' (its
    /// temporaries registers), a plain call for a `funcall' it leaves alone,
    /// else the tree rewrite.
    fn datum_rewrite(&mut self, b: &mut Builder, head: &str, args: &[Node<'_>]) -> Result<Rewrite> {
        Ok(Rewrite::Done(match head {
            "and" | "or" if args.is_empty() => Self::constant(b, if head == "and" { Value::TRUE } else { Value::NIL }),
            "and" | "or" => {
                let r = b.reg();
                let mut exits = vec![];
                for (i, &arg) in args.iter().enumerate() {
                    let value = self.expr_node(b, arg)?;
                    b.emit(Op::Move(r, value));
                    if i + 1 == args.len() {
                        break;
                    }
                    if head == "and" {
                        exits.push(b.emit(Op::Unless(r, 0)));
                    } else {
                        let next = b.emit(Op::Unless(r, 0));
                        exits.push(b.emit(Op::Jump(0)));
                        b.code[next] = Op::Unless(r, b.code.len());
                    }
                }
                let end = b.code.len();
                for exit in exits {
                    b.code[exit] = match b.code[exit] { Op::Unless(reg, _) => Op::Unless(reg, end), _ => Op::Jump(end) };
                }
                r
            }
            "cond" => {
                let mut clauses = Vec::with_capacity(args.len());
                for &clause in args {
                    let Some(items) = self.node_proper_items(clause) else { return Ok(Rewrite::Tree) };
                    clauses.push(items);
                }
                let r = b.reg();
                let mut exits = vec![];
                for items in clauses.iter().filter(|items| !items.is_empty()) {
                    let test = self.expr_node(b, items[0])?;
                    b.emit(Op::Move(r, test));
                    let next = b.emit(Op::Unless(r, 0));
                    if items.len() > 1 {
                        let value = self.progn_nodes(b, &items[1..])?;
                        b.emit(Op::Move(r, value));
                    }
                    exits.push(b.emit(Op::Jump(0)));
                    b.code[next] = Op::Unless(r, b.code.len());
                }
                b.emit(Op::Const(r, Value::NIL));
                let end = b.code.len();
                for exit in exits {
                    b.code[exit] = Op::Jump(end);
                }
                r
            }
            "prog1" | "prog2" => {
                let index = usize::from(head == "prog2");
                if args.len() <= index {
                    return Ok(Rewrite::Tree);
                }
                for &arg in &args[..index] {
                    self.expr_node(b, arg)?;
                }
                let value = self.expr_node(b, args[index])?;
                let r = b.reg();
                b.emit(Op::Move(r, value));
                self.progn_nodes(b, &args[index + 1..])?;
                r
            }
            "funcall" if !(args.len() == 3 && self.node_items(args[0]).is_ok_and(|q| q.len() == 2
                && (self.node_is(q[0], "function") || self.node_is(q[0], "quote")) && self.node_is(q[1], "maphash"))) =>
            {
                return Ok(Rewrite::Call);
            }
            _ => return Ok(Rewrite::Tree),
        }))
    }
    /// NODE's elements when it is a proper list, nil the empty one.
    fn node_proper_items<'a>(&self, node: Node<'a>) -> Option<Vec<Node<'a>>> {
        self.node_items(node).ok()
    }
    /// A datum `defvar' or `defconst' of ARGS, as the tree compiler lowers
    /// one (`expr_tree_call'), or None for a shape it signals for.
    fn defvar_node(&mut self, b: &mut Builder, head: &str, args: &[Node<'_>]) -> Result<Option<usize>> {
        if args.is_empty() || args.len() > 3 || (head == "defconst" && args.len() < 2) {
            return Ok(None);
        }
        let Some(name) = self.node_sym(args[0]).filter(|name| !matches!(*name, "nil" | "t")).map(str::to_owned) else {
            return Ok(None);
        };
        let slot = self.slot(&name);
        let symbol = Value::reference(slot + 1, 7);
        if args.len() > 1 {
            self.mutator.pending_specials.insert(name.clone());
            let quoted = Self::constant(b, symbol);
            let doc = match args.get(2) {
                Some(&doc) => self.node_literal(doc)?,
                None => Value::NIL,
            };
            let doc = Self::constant(b, doc);
            if head == "defconst" {
                // eval.c Fdefconst: the value first, then Fdefconst_1.
                let value = self.expr_node(b, args[1])?;
                self.call_registers(b, "defconst-1", &[quoted, value, doc]);
            } else {
                // eval.c defvar: declared before the value, for self-references.
                self.call_registers(b, "internal--define-uninitialized-variable", &[quoted, doc]);
                let bound = self.call_registers(b, "#:vm2-defvar-boundp", &[quoted]);
                let unbound = b.emit(Op::Unless(bound, 0));
                let done = b.emit(Op::Jump(0));
                b.code[unbound] = Op::Unless(bound, b.code.len());
                let value = self.expr_node(b, args[1])?;
                self.call_registers(b, "#:vm2-defvar-set-default", &[quoted, value]);
                b.code[done] = Op::Jump(b.code.len());
            }
        } else {
            b.local_specials.insert(name);
            // GNU Fdefvar (eval.c:944): see `expr_tree_call'.
            if b.file_level && b.env.is_empty() {
                let quoted = Self::constant(b, symbol);
                self.call_registers(b, "#:vm2-defvar-file-local", &[quoted]);
            }
        }
        Ok(Some(Self::constant(b, symbol)))
    }
    /// A `lambda' of datum parts ARGS and BODY, as `closure' compiles one
    /// that is no definition: its metadata (a docstring, `(:documentation
    /// FORM)', an interactive form) taken out, each converted alone.
    fn closure_node(&mut self, b: &mut Builder, args: Node<'_>, body: &[Node<'_>]) -> Result<usize> {
        let params = self.node_form(args)?;
        let params = params.list()?;
        let (mut doc, body) = if body.first().is_some_and(|&node| self.node_head_is(node, ":documentation")) {
            let documentation = self.node_form(body[0])?;
            (Some(self.closure_documentation(b, &documentation)?), &body[1..])
        } else {
            (None, body)
        };
        let i = usize::from(doc.is_none() && body.len() > 1 && self.node_is_string(body[0]));
        if i == 1 {
            let value = self.node_literal(body[0])?;
            doc = Some(Self::constant(b, value));
        }
        let iform = match body.get(i) {
            Some(&node) if self.node_head_is(node, "interactive") => Some(self.node_form(node)?),
            _ => None,
        };
        let nil = [Node::V(Value::NIL)];
        let start = i + usize::from(iform.is_some());
        let executable = if body.len() == start { &nil[..] } else { &body[start..] };
        self.closure_tail(b, params, doc, iform.as_ref(), executable, false)
    }
    /// `oclosure_argument' for a node.
    fn oclosure_node(&mut self, b: &mut Builder, node: Node<'_>) -> Result<usize> {
        match node {
            Node::F(form) => self.oclosure_argument(b, form),
            Node::V(_) => {
                let form = self.node_form(node)?;
                self.oclosure_argument(b, &form)
            }
        }
    }
}

impl Vm {
    /// Whether NODE is a symbol.
    fn node_is_symbol(&self, node: Node<'_>) -> bool {
        match node {
            Node::F(form) => matches!(form, Form::Sym(_) | Form::Generated(_)),
            Node::V(value) => self.value_symbol(value).is_some(),
        }
    }
    /// A well-formed `let' (STAR: `let*') of REST: its varlist, then its body.
    fn let_form(&mut self, b: &mut Builder, star: bool, rest: &[Node<'_>]) -> Result<usize> {
        let saved = b.env.clone();
        let saved_specials = b.local_specials.clone();
        let mut pending = vec![];
        let mut order: Vec<(Binding, bool)> = vec![];
        let mut dyn_count = 0;
        for spec in self.node_items(rest[0])? {
            let (name, init) = if self.node_is_symbol(spec) {
                (self.node_name(spec)?, None)
            } else {
                match self.node_items(spec) {
                    Ok(l) if !l.is_empty() && l.len() <= 2 => (self.node_name(l[0])?, l.get(1).copied()),
                    _ => return Err("bad let binding".into()),
                }
            };
            if matches!(name.source(), Some("nil" | "t")) {
                return Err("cannot bind a constant".into());
            }
            let value = if let Some(f) = init {
                self.expr_node(b, f)?
            } else {
                let r = b.reg();
                b.emit(Op::Const(r, Value::NIL));
                r
            };
            let reg = b.reg();
            b.emit(Op::Move(reg, value));
            let cell = !self.binds_dynamically(b, &name, true);
            if cell {
                b.emit(Op::Cell(reg));
            }
            // Code `eval' compiles binds as GNU's interpreter
            // does: dynamically when the symbol is special as
            // the binding is made (VM2-LATE-SPECIAL1).
            let late = cell && (self.mutator.evaluating || self.mutator.interpreting_source) && matches!(name, Name::Source(_));
            let bind = (name, Binding { reg, cell, late, shadow: None });
            if star {
                let dynamic = self.bind(b, &bind);
                dyn_count += dynamic;
                order.push((bind.1, dynamic == 1));
            } else {
                pending.push(bind);
            }
        }
        for bind in pending {
            let dynamic = self.bind(b, &bind);
            dyn_count += dynamic;
            order.push((bind.1, dynamic == 1));
        }
        let r = self.progn_nodes(b, &rest[1..])?;
        if order.iter().any(|(binding, _)| binding.late) {
            // Last bound first, as the dynamic stack unwinds,
            // each as `bind' made it.
            for &(binding, dynamic) in order.iter().rev() {
                if binding.late { b.emit(Op::UnbindLate(binding.reg)); }
                else if dynamic { b.emit(Op::Unbind(1)); }
            }
        } else if dyn_count != 0 {
            b.emit(Op::Unbind(dyn_count));
        }
        b.env = saved;
        b.local_specials = saved_specials;
        Ok(r)
    }
    /// A call headed by a symbol no name reaches, uninterned or of another
    /// obarray: the same call as a named head's, by its slot. GNU eval_sub
    /// reads its function cell like any symbol's.
    fn generated_call(&mut self, b: &mut Builder, id: GeneratedName, args: &[Node<'_>]) -> Result<usize> {
        let slot = self.generated_symbol(id).index(7)? - 1;
        if let Some(form) = self.special_form_alias_at(slot) {
            let mut aliased = vec![Form::Sym(form)];
            for &arg in args {
                aliased.push(self.node_form(arg)?);
            }
            return self.expr(b, &Form::List(aliased));
        }
        let void = self.function_void(slot);
        if self.mutator.defer_expansion_errors && void
            && self.mutator.reached_generated.take_if(|reached| *reached == id).is_none()
        {
            return Err("defer unresolved function".into());
        }
        let guard = if b.loader_order && void { Some(self.void_cell_guard(b, slot)) } else { None };
        let start = b.next;
        b.next += args.len();
        for (i, &f) in args.iter().enumerate() {
            let r = self.expr_node(b, f)?;
            b.emit(Op::Move(start + i, r));
        }
        let r = b.reg();
        b.emit(Op::Direct(r, slot, start, args.len()));
        if let Some(after) = guard {
            b.code[after] = Op::Jump(b.code.len());
        }
        Ok(r)
    }
}

#[cfg(test)]
mod tests {
    use crate::Vm;

    /// A special form is its interned symbol: an uninterned `quote` a macro
    /// makes heads a call of that symbol, in a body and at top level, as
    /// GNU's eval_sub finds no special form in it.
    #[test]
    fn an_uninterned_special_form_name_compiles_as_a_call() {
        let directory = std::env::temp_dir().join(format!("romacs-node-uninterned-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("uninterned.el");
        std::fs::write(&path, ";;; -*- lexical-binding: t -*-\n\
            (defmacro node-q () (list (make-symbol \"quote\") 7))\n\
            (defalias 'node-f (function (lambda () (node-q))))\n\
            (setq node-loaded t)\n\
            (node-q)\n").unwrap();
        let mut vm = Vm::new();
        vm.eval_source_raw("(defun internal-macroexpand-for-load (form &rest ignored) form)").unwrap();
        let loaded = vm.load_file_raw(&path);
        std::fs::remove_dir_all(directory).unwrap();
        let error = loaded.expect_err("the top-level call signals");
        assert!(error.contains("void-function"), "{error}");
        let called = vm.eval_source_raw("(condition-case e (node-f) (void-function (list (car e) (symbol-name (car (cdr e))) (intern-soft (car (cdr e))))))").unwrap();
        assert_eq!(vm.display(called).unwrap(), "(void-function \"quote\" nil)");
    }

    /// The datum lowerings of `and', `or', `cond', `prog1', `prog2',
    /// `defvar' and `defconst' give what GNU's special forms give, in a
    /// body and at top level of an eagerly expanded load.
    #[test]
    fn datum_lowerings_match_the_special_forms() {
        let directory = std::env::temp_dir().join(format!("romacs-node-lowerings-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("lowerings.el");
        std::fs::write(&path, ";;; -*- lexical-binding: t -*-\n\
            (setq node-bound 'kept)\n\
            (defvar node-bound (setq node-ran t))\n\
            (defvar node-self (list 'self (boundp 'node-self)))\n\
            (defconst node-const (+ 1 2) \"Doc.\")\n\
            (defvar node-dyn)\n\
            (defun node-dyn-reader () node-dyn)\n\
            (defalias 'node-forms (function (lambda ()\n\
              (list (and) (and 1 nil 3) (and 1 2) (or) (or nil 2) (or nil nil)\n\
                    (cond) (cond (nil 1) (2)) (cond nil (3)) (cond (t 1 2))\n\
                    (prog2 1 2 3) (let ((x 1)) (prog1 x (setq x 2))) (let ((x 1)) (or x (setq x 2)))\n\
                    (let ((node-dyn 'dynamic)) (node-dyn-reader))))))\n\
            (setq node-top (list (or nil 4) (cond ((and 1 nil) 5) (t 6)) (prog1 7 8)))\n").unwrap();
        let mut vm = Vm::new();
        vm.eval_source_raw("(defun internal-macroexpand-for-load (form &rest ignored) form)").unwrap();
        let loaded = vm.load_file_raw(&path);
        std::fs::remove_dir_all(directory).unwrap();
        loaded.unwrap();
        let shown = |vm: &mut Vm, source: &str| {
            let value = vm.eval_source_raw(source).unwrap();
            vm.display(value).unwrap()
        };
        assert_eq!(shown(&mut vm, "(node-forms)"), "(t nil 2 nil 2 nil nil 2 3 2 2 1 1 dynamic)");
        assert_eq!(shown(&mut vm, "node-top"), "(4 6 7)");
        assert_eq!(shown(&mut vm, "(list node-bound (boundp 'node-ran) node-self node-const (get 'node-const 'variable-documentation))"),
            "(kept nil (self nil) 3 \"Doc.\")");
    }
}
