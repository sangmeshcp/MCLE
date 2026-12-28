//! The evaluator.

use super::funcs::{self, Builtin, Signature};
use super::parse::{Kind, Lambda, Node, Param, SortTerm, Stage, Step};
use super::regex::Regex;
use super::value::{deep_eq, Arr, Val, MAX_VALUE_DEPTH};
use super::{Error, Limits};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

/// Most variable scopes one evaluation creates.
const MAX_FRAMES: usize = 200_000;

pub enum Function {
    Builtin(&'static Builtin, Signature),
    Lambda {
        def: Rc<Lambda>,
        signature: Option<Signature>,
        env: usize,
        input: Val,
        depth: usize,
    },
    Partial(Val, Vec<Option<Val>>, usize),
    /// `f ~> g`.
    Compose(Val, Val, usize),
    /// A `/.../` literal, which matches a string given to it.
    Regex(Rc<Regex>),
    /// The `next` of a match: the same search from a later position.
    RegexNext(Rc<Regex>, Rc<str>, usize),
    Transform {
        pattern: Rc<Node>,
        update: Rc<Node>,
        delete: Option<Rc<Node>>,
        env: usize,
    },
}

impl Function {
    /// How deeply the function holds other values, which bounds its drop.
    pub fn depth(&self) -> usize {
        match self {
            Function::Lambda { depth, .. }
            | Function::Partial(_, _, depth)
            | Function::Compose(_, _, depth) => *depth,
            _ => 1,
        }
    }

    /// How many of `(value, index, array)` a higher-order function passes.
    pub fn arity(&self) -> usize {
        match self {
            Function::Builtin(b, _) => b.arity,
            Function::Lambda { def, .. } => def.params.len(),
            Function::Partial(_, args, _) => args.iter().filter(|a| a.is_none()).count(),
            Function::Compose(..) | Function::Transform { .. } | Function::Regex(_) => 1,
            Function::RegexNext(..) => 0,
        }
    }
}

/// The values enclosing the context, for `%`.
type Anc = Option<Rc<Ancestor>>;

struct Ancestor {
    value: Val,
    parent: Anc,
}

impl Drop for Ancestor {
    fn drop(&mut self) {
        // A long chain must not drop recursively.
        let mut next = self.parent.take();
        while let Some(mut a) = next.and_then(Rc::into_inner) {
            next = a.parent.take();
        }
    }
}

/// For each object a transform matched: the fields to set and the names to remove.
type Changes = HashMap<usize, (Vec<(Rc<str>, Val)>, Vec<Rc<str>>)>;

/// One member of a path's stream when it binds variables or tracks parents.
#[derive(Clone)]
struct Tuple {
    value: Val,
    binds: Vec<(Rc<str>, Val)>,
    anc: Anc,
}

/// The result of an expression in tail position.
enum Outcome {
    Done(Val),
    /// A call still to be made: the function, its arguments and the context.
    Call(Val, Vec<Val>, Val),
}

struct Frame {
    vars: HashMap<Rc<str>, Val>,
    parent: Option<usize>,
}

pub struct Evaluator {
    frames: Vec<Frame>,
    depth: usize,
    limits: Limits,
    fuel: u64,
    ticks: u32,
    started: Instant,
    memory: u64,
    pub now_ms: i64,
    pub random: u64,
    /// `$$`.
    root: Val,
    anc: Anc,
    tracks_parents: bool,
    pub functions: super::Extensions,
}

fn uses_parent(node: &Node) -> bool {
    let mut open = vec![node];
    while let Some(n) = open.pop() {
        if matches!(n.kind, Kind::Parent) {
            return true;
        }
        open.extend(n.children());
    }
    false
}

pub fn boolean(v: &Val) -> bool {
    match v {
        Val::Undef | Val::Null | Val::Func(_) => false,
        Val::Bool(b) => *b,
        Val::Num(n) => *n != 0.0,
        Val::Str(s) => !s.is_empty(),
        Val::Arr(a) => a.items.iter().any(boolean),
        Val::Obj(o) => !o.entries.is_empty(),
    }
}

/// The depth of a function holding `values`.
fn nested<'a>(values: impl Iterator<Item = &'a Val>) -> Result<usize, Error> {
    let depth = values.map(Val::depth).max().unwrap_or(0) + 1;
    if depth >= MAX_VALUE_DEPTH {
        return Err(Error::new("U1001", "the functions are nested too deeply"));
    }
    Ok(depth)
}

fn partial(f: Val, holes: Vec<Option<Val>>) -> Result<Val, Error> {
    let depth = nested(holes.iter().flatten().chain([&f]))?;
    Ok(Val::Func(Rc::new(Function::Partial(f, holes, depth))))
}

fn compose(first: Val, second: Val) -> Result<Val, Error> {
    let depth = nested([&first, &second].into_iter())?;
    Ok(Val::Func(Rc::new(Function::Compose(first, second, depth))))
}

/// JSONata's `append`: two values as one flat array.
pub fn append(a: Val, b: Val) -> Result<Val, Error> {
    if a.is_undef() {
        return Ok(b);
    }
    if b.is_undef() {
        return Ok(a);
    }
    let mut items = a.items().to_vec();
    items.extend_from_slice(b.items());
    Val::seq(items)
}

fn normalize(v: Val, keep_array: bool) -> Result<Val, Error> {
    Ok(match v {
        Val::Arr(a) if a.seq => {
            let keep = a.keep || keep_array;
            match a.items.len() {
                0 => Val::Undef,
                1 if !keep => a.items[0].clone(),
                _ if keep != a.keep => a.flagged(true, keep, a.cons),
                _ => Val::Arr(a),
            }
        }
        v => v,
    })
}

impl Evaluator {
    pub fn new(limits: Limits, root: Val, expr: &Node) -> Self {
        Evaluator {
            frames: vec![Frame {
                vars: HashMap::new(),
                parent: None,
            }],
            depth: 0,
            fuel: limits.steps,
            memory: limits.memory,
            limits,
            ticks: 0,
            started: Instant::now(),
            now_ms: 0,
            random: 0,
            root,
            anc: None,
            tracks_parents: uses_parent(expr),
            functions: super::Extensions::default(),
        }
    }

    pub fn bind(&mut self, name: &str, value: Val) {
        self.frames[0].vars.insert(Rc::from(name), value);
    }

    /// The next of the pseudo-random numbers this evaluation draws.
    pub fn next_random(&mut self) -> u64 {
        self.random = self.random.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.random;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn tick(&mut self, work: u64) -> Result<(), Error> {
        self.fuel = self
            .fuel
            .checked_sub(work)
            .ok_or_else(|| Error::new("U1001", "the expression took too many steps"))?;
        self.ticks = self.ticks.wrapping_add(1);
        if (self.ticks % 512 == 0 || work > 512) && self.started.elapsed() > self.limits.time {
            return Err(Error::new("U1001", "the expression took too long"));
        }
        Ok(())
    }

    /// Accounts for memory an operation allocates.
    pub fn charge(&mut self, units: u64) -> Result<(), Error> {
        self.memory = self
            .memory
            .checked_sub(units)
            .ok_or_else(|| Error::new("U1001", "the expression used too much memory"))?;
        self.tick(units / 4)
    }

    pub fn regex_find(
        &mut self,
        re: &Regex,
        text: &str,
        from: usize,
    ) -> Result<Option<super::regex::Match>, Error> {
        re.find(text, from, &mut self.fuel)
    }

    fn scope(&mut self, parent: usize) -> Result<usize, Error> {
        if self.frames.len() >= MAX_FRAMES {
            return Err(Error::new(
                "U1001",
                "the expression recursed too many times",
            ));
        }
        self.frames.push(Frame {
            vars: HashMap::new(),
            parent: Some(parent),
        });
        Ok(self.frames.len() - 1)
    }

    fn lookup_var(&mut self, env: usize, name: &str) -> Result<Val, Error> {
        let mut at = Some(env);
        while let Some(i) = at {
            if let Some(v) = self.frames[i].vars.get(name) {
                return Ok(v.clone());
            }
            at = self.frames[i].parent;
        }
        funcs::builtin(name, &self.functions)
    }

    pub fn evaluate(&mut self, node: &Node, input: &Val, env: usize) -> Result<Val, Error> {
        self.tick(1)?;
        self.depth += 1;
        if self.depth > self.limits.depth {
            return Err(Error::new("U1001", "the expression recursed too deeply"));
        }
        let result = self.evaluate_here(node, input, env);
        self.depth -= 1;
        result
    }

    fn evaluate_here(&mut self, node: &Node, input: &Val, env: usize) -> Result<Val, Error> {
        let mut result = self.evaluate_kind(node, input, env)?;
        for p in &node.predicates {
            result = self.filter(&result, p, env)?;
        }
        if let (Some(pairs), false) = (&node.group, matches!(node.kind, Kind::Path { .. })) {
            result = self.group(pairs, &result, env)?;
        }
        normalize(result, node.keep_array)
    }

    fn evaluate_kind(&mut self, node: &Node, input: &Val, env: usize) -> Result<Val, Error> {
        Ok(match &node.kind {
            Kind::Null => Val::Null,
            Kind::Bool(b) => Val::Bool(*b),
            Kind::Num(n) => Val::Num(*n),
            Kind::Str(s) => Val::str(s),
            Kind::Regex(re) => Val::Func(Rc::new(Function::Regex(re.clone()))),
            Kind::Name(name) => self.lookup(input, name)?,
            Kind::Var(name) if name.is_empty() => input.clone(),
            Kind::Var(name) if name == "$" => self.root.clone(),
            Kind::Var(name) => self.lookup_var(env, name)?,
            Kind::Wildcard => {
                let mut out = Vec::new();
                for (v, _) in self.wildcard(input, &None)? {
                    out.push(v);
                }
                self.charge(out.len() as u64)?;
                Val::seq(out)?
            }
            Kind::Descendant => {
                let mut out = Vec::new();
                for (v, _) in self.descendants(input, &None)? {
                    out.push(v);
                }
                Val::seq(out)?
            }
            Kind::Parent => {
                self.anc.as_ref().map(|a| a.value.clone()).ok_or_else(|| {
                    Error::new("S0217", "the parent of this value cannot be found")
                })?
            }
            Kind::Path {
                steps,
                keep_singleton,
            } => self.path(steps, *keep_singleton, node.group.as_deref(), input, env)?,
            Kind::Sort(_) => return Err(Error::new("S0201", "order-by outside a path")),
            Kind::Neg(a) => match self.evaluate(a, input, env)? {
                Val::Undef => Val::Undef,
                Val::Num(n) => Val::Num(-n),
                _ => {
                    return Err(Error::new(
                        "D1002",
                        "cannot negate a value that is not a number",
                    ))
                }
            },
            Kind::Array { items, cons } => {
                let mut out = Vec::new();
                for item in items {
                    self.tick(1)?;
                    let v = self.evaluate(item, input, env)?;
                    match v {
                        Val::Undef => {}
                        v if matches!(item.kind, Kind::Array { .. }) => out.push(v),
                        v => {
                            self.charge(v.items().len() as u64)?;
                            out.extend_from_slice(v.items());
                        }
                    }
                }
                Arr::build(out, false, false, *cons)?
            }
            Kind::Object(pairs) => self.group(pairs, input, env)?,
            Kind::Block(items) => {
                let env = self.scope(env)?;
                let mut result = Val::Undef;
                for item in items {
                    result = self.evaluate(item, input, env)?;
                }
                result
            }
            Kind::Binary(op, a, b) => self.binary(op, a, b, input, env)?,
            Kind::Range(a, b) => {
                let a = self.evaluate(a, input, env)?;
                let b = self.evaluate(b, input, env)?;
                self.range(&a, &b)?
            }
            Kind::Cond(test, then, other) => {
                if boolean(&self.evaluate(test, input, env)?) {
                    self.evaluate(then, input, env)?
                } else {
                    match other {
                        Some(o) => self.evaluate(o, input, env)?,
                        None => Val::Undef,
                    }
                }
            }
            Kind::Bind(name, value) => {
                let v = self.evaluate(value, input, env)?;
                self.frames[env]
                    .vars
                    .insert(Rc::from(name.as_str()), v.clone());
                v
            }
            Kind::Call(callee, args) => {
                let (f, args) = self.prepare_call(callee, args, input, env, None)?;
                match args {
                    Ok(args) => self.apply(&f, args, input)?,
                    Err(holes) => partial(f, holes)?,
                }
            }
            Kind::Lambda(def) => {
                let signature = match &def.signature {
                    Some(s) => Some(Signature::parse(s)?),
                    None => None,
                };
                let depth = nested(std::iter::once(input))?;
                Val::Func(Rc::new(Function::Lambda {
                    def: def.clone(),
                    signature,
                    env,
                    input: input.clone(),
                    depth,
                }))
            }
            Kind::Apply(lhs, rhs) => {
                let left = self.evaluate(lhs, input, env)?;
                match &rhs.kind {
                    Kind::Call(callee, args)
                        if rhs.predicates.is_empty()
                            && rhs.group.is_none()
                            && !args.iter().any(|a| matches!(a, Param::Hole)) =>
                    {
                        let (f, args) = self.prepare_call(callee, args, input, env, Some(left))?;
                        match args {
                            Ok(args) => {
                                let r = self.apply(&f, args, input)?;
                                normalize(r, rhs.keep_array)?
                            }
                            Err(holes) => partial(f, holes)?,
                        }
                    }
                    _ => {
                        let f = self.evaluate(rhs, input, env)?;
                        if !f.is_func() {
                            return Err(Error::new(
                                "T2006",
                                "the right side of ~> must be a function",
                            ));
                        }
                        if left.is_func() {
                            compose(left, f)?
                        } else {
                            self.apply(&f, vec![left], input)?
                        }
                    }
                }
            }
            Kind::Transform {
                pattern,
                update,
                delete,
            } => Val::Func(Rc::new(Function::Transform {
                pattern: pattern.clone(),
                update: update.clone(),
                delete: delete.clone(),
                env,
            })),
        })
    }

    /// Evaluates the function and arguments of a call. `Err` holds the arguments of a partial
    /// application.
    #[allow(clippy::type_complexity)]
    fn prepare_call(
        &mut self,
        callee: &Node,
        args: &[Param],
        input: &Val,
        env: usize,
        first: Option<Val>,
    ) -> Result<(Val, Result<Vec<Val>, Vec<Option<Val>>>), Error> {
        let f = self.evaluate(callee, input, env)?;
        let partial = args.iter().any(|a| matches!(a, Param::Hole));
        // `sum(x)` for `$sum(x)`.
        let forgot = || match &callee.kind {
            Kind::Path { steps, .. } => match steps.first().map(|s| &s.expr.kind) {
                Some(Kind::Name(n)) => funcs::exists(n),
                _ => false,
            },
            _ => false,
        };
        if !f.is_func() {
            return Err(match (partial, forgot()) {
                (false, true) => Error::new("T1005", "a function name is missing its $"),
                (false, false) => Error::new("T1006", "called a value that is not a function"),
                (true, true) => Error::new("T1007", "a function name is missing its $"),
                (true, false) => {
                    Error::new("T1008", "partially applied a value that is not a function")
                }
            });
        }
        let mut given: Vec<Option<Val>> = first.map(Some).into_iter().collect();
        for a in args {
            given.push(match a {
                Param::Given(n) => Some(self.evaluate(n, input, env)?),
                Param::Hole => None,
            });
        }
        Ok((
            f,
            if partial {
                Err(given)
            } else {
                Ok(given.into_iter().flatten().collect())
            },
        ))
    }

    /// Calls a function; `context` stands in for a missing argument that accepts it.
    pub fn apply(&mut self, f: &Val, args: Vec<Val>, context: &Val) -> Result<Val, Error> {
        self.tick(1)?;
        self.depth += 1;
        if self.depth > self.limits.depth {
            return Err(Error::new("U1001", "the expression recursed too deeply"));
        }
        let result = self.apply_here(f.clone(), args, context.clone());
        self.depth -= 1;
        result
    }

    fn apply_here(
        &mut self,
        mut f: Val,
        mut args: Vec<Val>,
        mut context: Val,
    ) -> Result<Val, Error> {
        loop {
            self.tick(1)?;
            let Val::Func(func) = &f else {
                return Err(Error::new("T1006", "called a value that is not a function"));
            };
            return match &**func {
                Function::Builtin(b, signature) => {
                    let args = signature.validate(args, &context, b.name)?;
                    self.tick(args.iter().map(Val::size).sum::<u64>() / 4)?;
                    (b.run)(self, args, &context)
                }
                Function::Partial(inner, holes, _) => {
                    let mut given = args.into_iter();
                    let args = holes
                        .iter()
                        .map(|h| match h {
                            Some(v) => v.clone(),
                            None => given.next().unwrap_or_default(),
                        })
                        .collect();
                    self.apply(inner, args, &context)
                }
                Function::Compose(first, second, _) => {
                    let v = self.apply(first, args, &context)?;
                    self.apply(second, vec![v], &context)
                }
                Function::Regex(re) => match args.first() {
                    Some(Val::Str(s)) => funcs::regex_match(self, re, s, 0),
                    _ => Ok(Val::Undef),
                },
                Function::RegexNext(re, s, from) => funcs::regex_match(self, re, s, *from),
                Function::Transform {
                    pattern,
                    update,
                    delete,
                    env,
                } => {
                    let target = args.into_iter().next().unwrap_or_default();
                    self.transform(&target, pattern, update, delete.as_deref(), *env)
                }
                Function::Lambda {
                    def,
                    signature,
                    env,
                    input,
                    ..
                } => {
                    if let Some(s) = signature {
                        args = s.validate(args, &context, "a lambda")?;
                    }
                    let scope = self.scope(*env)?;
                    let mut given = args.into_iter();
                    for p in &def.params {
                        let v = given.next().unwrap_or_default();
                        self.charge(1)?;
                        self.frames[scope].vars.insert(Rc::from(p.as_str()), v);
                    }
                    let input = input.clone();
                    match self.tail(&def.body, &input, scope)? {
                        Outcome::Done(v) => Ok(v),
                        // A call in tail position replaces this one.
                        Outcome::Call(next, next_args, next_context) => {
                            f = next;
                            args = next_args;
                            context = next_context;
                            continue;
                        }
                    }
                }
            };
        }
    }

    fn tail(&mut self, node: &Node, input: &Val, env: usize) -> Result<Outcome, Error> {
        self.tick(1)?;
        if !node.predicates.is_empty() || node.group.is_some() || node.keep_array {
            return self.evaluate(node, input, env).map(Outcome::Done);
        }
        Ok(match &node.kind {
            Kind::Cond(test, then, other) => {
                if boolean(&self.evaluate(test, input, env)?) {
                    self.tail(then, input, env)?
                } else {
                    match other {
                        Some(o) => self.tail(o, input, env)?,
                        None => Outcome::Done(Val::Undef),
                    }
                }
            }
            Kind::Block(items) if !items.is_empty() => {
                let env = self.scope(env)?;
                for item in &items[..items.len() - 1] {
                    self.evaluate(item, input, env)?;
                }
                self.tail(&items[items.len() - 1], input, env)?
            }
            Kind::Call(callee, args) if !args.iter().any(|a| matches!(a, Param::Hole)) => {
                let (f, args) = self.prepare_call(callee, args, input, env, None)?;
                Outcome::Call(f, args.unwrap_or_default(), input.clone())
            }
            _ => Outcome::Done(self.evaluate(node, input, env)?),
        })
    }

    fn lookup(&mut self, input: &Val, name: &str) -> Result<Val, Error> {
        match input {
            Val::Obj(o) => {
                self.tick(o.entries.len() as u64 / 16)?;
                Ok(o.get(name).cloned().unwrap_or_default())
            }
            Val::Arr(a) => {
                let mut out = Vec::new();
                for item in &a.items {
                    self.tick(1)?;
                    let v = self.lookup(item, name)?;
                    out.extend_from_slice(v.items());
                }
                self.charge(out.len() as u64)?;
                Val::seq(out)
            }
            _ => Ok(Val::Undef),
        }
    }

    /// The fields or items under `value`, each with its parent chain.
    fn wildcard(&mut self, value: &Val, anc: &Anc) -> Result<Vec<(Val, Anc)>, Error> {
        let mut out = Vec::new();
        match value {
            Val::Obj(o) => {
                let parent = self.child_of(value, anc);
                let mut open: Vec<Val> = o.entries.iter().rev().map(|e| e.1.clone()).collect();
                while let Some(v) = open.pop() {
                    self.tick(1)?;
                    match v {
                        Val::Arr(a) => open.extend(a.items.iter().rev().cloned()),
                        v => out.push((v, parent.clone())),
                    }
                }
            }
            // Only the whole input can be an array here: its items are the values.
            Val::Arr(a) => {
                let mut open: Vec<Val> = a.items.iter().rev().cloned().collect();
                while let Some(v) = open.pop() {
                    self.tick(1)?;
                    match v {
                        Val::Arr(a) => open.extend(a.items.iter().rev().cloned()),
                        v => out.push((v, anc.clone())),
                    }
                }
            }
            _ => {}
        }
        Ok(out)
    }

    fn child_of(&self, value: &Val, anc: &Anc) -> Anc {
        if !self.tracks_parents {
            return None;
        }
        Some(Rc::new(Ancestor {
            value: value.clone(),
            parent: anc.clone(),
        }))
    }

    /// Every value at and under `value`, arrays themselves excluded, in document order.
    fn descendants(&mut self, value: &Val, anc: &Anc) -> Result<Vec<(Val, Anc)>, Error> {
        let mut out = Vec::new();
        let mut open = vec![(value.clone(), anc.clone())];
        while let Some((v, anc)) = open.pop() {
            self.tick(1)?;
            match &v {
                Val::Undef => {}
                Val::Arr(a) => open.extend(a.items.iter().rev().map(|i| (i.clone(), anc.clone()))),
                Val::Obj(o) => {
                    let parent = self.child_of(&v, &anc);
                    open.extend(
                        o.entries
                            .iter()
                            .rev()
                            .map(|e| (e.1.clone(), parent.clone())),
                    );
                    self.charge(1)?;
                    out.push((v, anc));
                }
                _ => {
                    self.charge(1)?;
                    out.push((v, anc));
                }
            }
        }
        Ok(out)
    }

    fn filter(&mut self, input: &Val, predicate: &Node, env: usize) -> Result<Val, Error> {
        let items = input.items();
        let len = items.len() as f64;
        let index = |n: f64| {
            let n = n.floor();
            if n < 0.0 {
                n + len
            } else {
                n
            }
        };
        if let Kind::Num(n) = predicate.kind {
            let i = index(n);
            return match items.get(i as usize).filter(|_| i >= 0.0) {
                Some(v @ Val::Arr(_)) => Ok(v.clone()),
                Some(v) => Val::seq(vec![v.clone()]),
                None => Val::seq(Vec::new()),
            };
        }
        let mut out = Vec::new();
        for (i, item) in items.iter().enumerate() {
            let r = self.evaluate(predicate, item, env)?;
            if self.selects(&r, i, len)? {
                self.charge(1)?;
                out.push(item.clone());
            }
        }
        Val::seq(out)
    }

    /// Whether a predicate's value keeps the item at position `i`.
    fn selects(&mut self, r: &Val, i: usize, len: f64) -> Result<bool, Error> {
        let hits = |n: f64| {
            let n = n.floor();
            (if n < 0.0 { n + len } else { n }) == i as f64
        };
        Ok(match r {
            Val::Num(n) => hits(*n),
            Val::Arr(a) if !a.items.is_empty() && a.items.iter().all(|v| v.as_num().is_some()) => {
                self.tick(a.items.len() as u64)?;
                a.items.iter().filter_map(Val::as_num).any(hits)
            }
            v => boolean(v),
        })
    }

    fn path(
        &mut self,
        steps: &[Step],
        keep_singleton: bool,
        group: Option<&[(Node, Node)]>,
        input: &Val,
        env: usize,
    ) -> Result<Val, Error> {
        let tuples = self.tracks_parents
            || steps.iter().any(|s| {
                s.focus.is_some()
                    || s.index.is_some()
                    || s.stages.iter().any(|s| matches!(s, Stage::Index(_)))
            });
        let starts_with_var = matches!(steps.first().map(|s| &s.expr.kind), Some(Kind::Var(_)));
        // An array given as the whole input is one context, not a sequence of them.
        let root = |a: &Rc<Arr>| matches!(&self.root, Val::Arr(r) if Rc::ptr_eq(r, a));
        let mut current = match input {
            Val::Arr(a) if !starts_with_var && !root(a) => a.items.clone(),
            v => vec![v.clone()],
        };
        let mut output = Val::Undef;
        if tuples {
            let stream = self.tuple_path(steps, current, env)?;
            if let Some(pairs) = group {
                return self.group_tuples(pairs, &stream, env);
            }
            output = Val::seq(stream.into_iter().map(|t| t.value).collect())?;
        } else {
            for (i, step) in steps.iter().enumerate() {
                output = if i == 0 && matches!(step.expr.kind, Kind::Array { .. }) {
                    let mut v = self.evaluate(&step.expr, input, env)?;
                    for s in &step.stages {
                        if let Stage::Filter(p) = s {
                            v = self.filter(&v, p, env)?;
                        }
                    }
                    v
                } else {
                    self.step(step, &current, env, i + 1 == steps.len())?
                };
                if output.items().is_empty() {
                    break;
                }
                current = output.items().to_vec();
            }
        }
        if keep_singleton {
            output = match &output {
                Val::Arr(a) if !a.cons || a.seq => a.flagged(a.seq, true, a.cons),
                Val::Undef => Val::Undef,
                v => Arr::build(vec![v.clone()], true, true, false)?,
            };
        }
        match group {
            Some(pairs) => self.group(pairs, &output, env),
            None => Ok(output),
        }
    }

    fn step(&mut self, step: &Step, input: &[Val], env: usize, last: bool) -> Result<Val, Error> {
        if let Kind::Sort(terms) = &step.expr.kind {
            let stream = input
                .iter()
                .map(|v| Tuple {
                    value: v.clone(),
                    binds: Vec::new(),
                    anc: None,
                })
                .collect();
            let sorted = self.sort_tuples(terms, stream, env)?;
            let mut out = Val::seq(sorted.into_iter().map(|t| t.value).collect())?;
            for s in &step.stages {
                if let Stage::Filter(p) = s {
                    out = self.filter(&out, p, env)?;
                }
            }
            return Ok(out);
        }
        let mut results = Vec::new();
        for item in input {
            let mut r = self.evaluate(&step.expr, item, env)?;
            for s in &step.stages {
                if let Stage::Filter(p) = s {
                    r = self.filter(&r, p, env)?;
                }
            }
            if !r.is_undef() {
                results.push(r);
            }
        }
        if last && results.len() == 1 && matches!(&results[0], Val::Arr(a) if !a.seq) {
            return Ok(results.pop().unwrap_or_default());
        }
        let mut out = Vec::new();
        for r in results {
            match &r {
                Val::Arr(a) if !a.cons => {
                    self.charge(a.items.len() as u64)?;
                    out.extend_from_slice(&a.items);
                }
                _ => out.push(r),
            }
        }
        Val::seq(out)
    }

    /// A scope holding a tuple's bindings.
    fn bound(&mut self, t: &Tuple, env: usize) -> Result<usize, Error> {
        if t.binds.is_empty() {
            return Ok(env);
        }
        let scope = self.scope(env)?;
        self.charge(t.binds.len() as u64)?;
        for (k, v) in &t.binds {
            self.frames[scope].vars.insert(k.clone(), v.clone());
        }
        Ok(scope)
    }

    fn in_tuple(&mut self, node: &Node, t: &Tuple, env: usize) -> Result<Val, Error> {
        let scope = self.bound(t, env)?;
        let saved = std::mem::replace(&mut self.anc, t.anc.clone());
        let r = self.evaluate(node, &t.value, scope);
        self.anc = saved;
        r
    }

    fn tuple_path(
        &mut self,
        steps: &[Step],
        input: Vec<Val>,
        env: usize,
    ) -> Result<Vec<Tuple>, Error> {
        let mut stream: Vec<Tuple> = input
            .into_iter()
            .map(|value| Tuple {
                value,
                binds: Vec::new(),
                anc: self.anc.clone(),
            })
            .collect();
        for step in steps {
            if let Kind::Sort(terms) = &step.expr.kind {
                stream = self.sort_tuples(terms, stream, env)?;
                if let Some(name) = &step.index {
                    index_tuples(&mut stream, name);
                }
                stream = self.stages(&step.stages, stream, env)?;
                continue;
            }
            let mut next = Vec::new();
            for t in &stream {
                self.tick(1)?;
                let found: Vec<(Val, Anc)> = match &step.expr.kind {
                    Kind::Parent => {
                        let a = t.anc.as_ref().ok_or_else(|| {
                            Error::new("S0217", "the parent of this value cannot be found")
                        })?;
                        vec![(a.value.clone(), a.parent.clone())]
                    }
                    // Parents reach through `a.(b.c)`.
                    Kind::Block(items)
                        if matches!(
                            items.as_slice(),
                            [Node {
                                kind: Kind::Path { .. },
                                group: None,
                                ..
                            }]
                        ) =>
                    {
                        let Kind::Path { steps, .. } = &items[0].kind else {
                            continue;
                        };
                        let scope = self.bound(t, env)?;
                        let saved = std::mem::replace(&mut self.anc, t.anc.clone());
                        let inner = self.tuple_path(steps, vec![t.value.clone()], scope);
                        self.anc = saved;
                        inner?.into_iter().map(|t| (t.value, t.anc)).collect()
                    }
                    kind => {
                        let plain = step.expr.predicates.is_empty() && step.expr.group.is_none();
                        match kind {
                            Kind::Name(n) if plain => self.named(&t.value, n, &t.anc)?,
                            Kind::Wildcard if plain => self.wildcard(&t.value, &t.anc)?,
                            Kind::Descendant if plain => self.descendants(&t.value, &t.anc)?,
                            _ => {
                                let v = self.in_tuple(&step.expr, t, env)?;
                                match &v {
                                    Val::Arr(a) if !a.cons => {
                                        a.items.iter().map(|v| (v.clone(), t.anc.clone())).collect()
                                    }
                                    Val::Undef => Vec::new(),
                                    _ => vec![(v, t.anc.clone())],
                                }
                            }
                        }
                    }
                };
                self.charge(found.len() as u64 * (1 + t.binds.len() as u64))?;
                let mut group = Vec::with_capacity(found.len());
                for (j, (value, anc)) in found.into_iter().enumerate() {
                    let mut new = t.clone();
                    if let Some(name) = &step.focus {
                        set_bind(&mut new.binds, name, value);
                    } else {
                        new.value = value;
                        new.anc = anc;
                    }
                    if let Some(name) = &step.index {
                        set_bind(&mut new.binds, name, Val::Num(j as f64));
                    }
                    group.push(new);
                }
                // Filters see one input's results, except in a join.
                if step.focus.is_none() {
                    group = self.stages(&step.stages, group, env)?;
                }
                next.extend(group);
            }
            stream = next;
            if step.focus.is_some() {
                stream = self.stages(&step.stages, stream, env)?;
            }
            if stream.is_empty() {
                break;
            }
        }
        Ok(stream)
    }

    fn named(&mut self, value: &Val, name: &str, anc: &Anc) -> Result<Vec<(Val, Anc)>, Error> {
        self.tick(1)?;
        Ok(match value {
            Val::Obj(o) => match o.get(name) {
                Some(v) => {
                    let v = v.clone();
                    let parent = self.child_of(value, anc);
                    v.items()
                        .iter()
                        .map(|i| (i.clone(), parent.clone()))
                        .collect()
                }
                None => Vec::new(),
            },
            Val::Arr(a) => {
                let mut out = Vec::new();
                for item in &a.items {
                    out.extend(self.named(item, name, anc)?);
                }
                out
            }
            _ => Vec::new(),
        })
    }

    fn stages(
        &mut self,
        stages: &[Stage],
        mut stream: Vec<Tuple>,
        env: usize,
    ) -> Result<Vec<Tuple>, Error> {
        for stage in stages {
            match stage {
                Stage::Index(name) => index_tuples(&mut stream, name),
                Stage::Filter(p) => {
                    let len = stream.len() as f64;
                    let mut kept = Vec::new();
                    for (i, t) in stream.into_iter().enumerate() {
                        let r = match p.kind {
                            Kind::Num(n) => Val::Num(n),
                            _ => self.in_tuple(p, &t, env)?,
                        };
                        if self.selects(&r, i, len)? {
                            kept.push(t);
                        }
                    }
                    stream = kept;
                }
            }
        }
        Ok(stream)
    }

    fn sort_tuples(
        &mut self,
        terms: &[SortTerm],
        stream: Vec<Tuple>,
        env: usize,
    ) -> Result<Vec<Tuple>, Error> {
        let mut keyed = Vec::with_capacity(stream.len());
        for t in stream {
            let mut keys = Vec::with_capacity(terms.len());
            for term in terms {
                keys.push(self.in_tuple(&term.expr, &t, env)?);
            }
            keyed.push((keys, t));
        }
        for (i, _) in terms.iter().enumerate() {
            let mut kind = None;
            for (keys, _) in &keyed {
                let k = match &keys[i] {
                    Val::Undef => continue,
                    Val::Num(_) => 0,
                    Val::Str(_) => 1,
                    _ => {
                        return Err(Error::new("T2008", "order-by needs numbers or strings"));
                    }
                };
                if kind.replace(k).is_some_and(|was| was != k) {
                    return Err(Error::new(
                        "T2007",
                        "order-by cannot mix numbers and strings",
                    ));
                }
            }
        }
        self.tick(keyed.len() as u64 * 16)?;
        keyed.sort_by(|(a, _), (b, _)| {
            use std::cmp::Ordering;
            for (i, term) in terms.iter().enumerate() {
                let order = match (&a[i], &b[i]) {
                    (Val::Undef, Val::Undef) => Ordering::Equal,
                    // Missing keys go last in either direction.
                    (Val::Undef, _) => return Ordering::Greater,
                    (_, Val::Undef) => return Ordering::Less,
                    (Val::Num(a), Val::Num(b)) => a.partial_cmp(b).unwrap_or(Ordering::Equal),
                    (Val::Str(a), Val::Str(b)) => a.cmp(b),
                    _ => Ordering::Equal,
                };
                if order != Ordering::Equal {
                    return if term.descending {
                        order.reverse()
                    } else {
                        order
                    };
                }
            }
            Ordering::Equal
        });
        Ok(keyed.into_iter().map(|k| k.1).collect())
    }

    /// An object constructor, or the grouping of a sequence.
    fn group(&mut self, pairs: &[(Node, Node)], input: &Val, env: usize) -> Result<Val, Error> {
        let mut stream: Vec<Tuple> = input
            .items()
            .iter()
            .map(|v| Tuple {
                value: v.clone(),
                binds: Vec::new(),
                anc: self.anc.clone(),
            })
            .collect();
        if stream.is_empty() {
            stream.push(Tuple {
                value: Val::Undef,
                binds: Vec::new(),
                anc: self.anc.clone(),
            });
        }
        self.group_tuples(pairs, &stream, env)
    }

    fn group_tuples(
        &mut self,
        pairs: &[(Node, Node)],
        stream: &[Tuple],
        env: usize,
    ) -> Result<Val, Error> {
        let mut order: Vec<(Rc<str>, usize, Vec<usize>)> = Vec::new();
        let mut at: HashMap<Rc<str>, usize> = HashMap::new();
        for (i, t) in stream.iter().enumerate() {
            for (pair, (key, _)) in pairs.iter().enumerate() {
                let k = match self.in_tuple(key, t, env)? {
                    Val::Str(k) => k,
                    Val::Undef => continue,
                    _ => return Err(Error::new("T1003", "an object key must be a string")),
                };
                self.charge(1)?;
                match at.get(&k) {
                    Some(&g) => {
                        if order[g].1 != pair {
                            return Err(Error::new(
                                "D1009",
                                format!("two expressions give the key {k:?}"),
                            ));
                        }
                        order[g].2.push(i);
                    }
                    None => {
                        at.insert(k.clone(), order.len());
                        order.push((k, pair, vec![i]));
                    }
                }
            }
        }
        let mut entries = Vec::with_capacity(order.len());
        for (key, pair, members) in order {
            let mut t = stream[members[0]].clone();
            if members.len() > 1 {
                let flat = |values: Vec<&Val>| -> Result<Val, Error> {
                    let mut out = Vec::new();
                    for v in values {
                        out.extend_from_slice(v.items());
                    }
                    Val::seq(out)
                };
                self.charge(members.len() as u64)?;
                t.value = flat(members.iter().map(|&m| &stream[m].value).collect())?;
                for (name, v) in &mut t.binds {
                    let all = members
                        .iter()
                        .filter_map(|&m| stream[m].binds.iter().find(|b| b.0 == *name))
                        .map(|b| &b.1)
                        .collect();
                    *v = flat(all)?;
                }
            }
            let v = self.in_tuple(&pairs[pair].1, &t, env)?;
            if !v.is_undef() {
                entries.push((key, v));
            }
        }
        Val::object(entries)
    }

    fn binary(
        &mut self,
        op: &str,
        a: &Node,
        b: &Node,
        input: &Val,
        env: usize,
    ) -> Result<Val, Error> {
        let l = self.evaluate(a, input, env)?;
        match op {
            "and" => {
                return Ok(Val::Bool(
                    boolean(&l) && boolean(&self.evaluate(b, input, env)?),
                ))
            }
            "or" => {
                return Ok(Val::Bool(
                    boolean(&l) || boolean(&self.evaluate(b, input, env)?),
                ))
            }
            "?:" => {
                return if boolean(&l) {
                    Ok(l)
                } else {
                    self.evaluate(b, input, env)
                }
            }
            "??" => {
                return if l.is_undef() {
                    self.evaluate(b, input, env)
                } else {
                    Ok(l)
                }
            }
            _ => {}
        }
        let r = self.evaluate(b, input, env)?;
        Ok(match op {
            "+" | "-" | "*" | "/" | "%" => {
                let number = |v: &Val, code| match v {
                    Val::Undef => Ok(None),
                    Val::Num(n) => Ok(Some(*n)),
                    _ => Err(Error::new(code, format!("{op} needs numbers"))),
                };
                let (x, y) = (number(&l, "T2001")?, number(&r, "T2002")?);
                let (Some(x), Some(y)) = (x, y) else {
                    return Ok(Val::Undef);
                };
                let n = match op {
                    "+" => x + y,
                    "-" => x - y,
                    "*" => x * y,
                    "/" => x / y,
                    _ => x % y,
                };
                // A division by zero is an error only once the value is used as text or JSON.
                if op != "/" && !n.is_finite() {
                    return Err(Error::new(
                        "D1001",
                        format!("{op} gave a number out of range"),
                    ));
                }
                Val::Num(n)
            }
            "=" | "!=" => {
                Val::Bool(!l.is_undef() && !r.is_undef() && (deep_eq(&l, &r) == (op == "=")))
            }
            "<" | ">" | "<=" | ">=" => {
                let comparable = |v: &Val| matches!(v, Val::Undef | Val::Num(_) | Val::Str(_));
                if !comparable(&l) || !comparable(&r) {
                    return Err(Error::new(
                        "T2010",
                        format!("{op} needs numbers or strings"),
                    ));
                }
                let order = match (&l, &r) {
                    (Val::Undef, _) | (_, Val::Undef) => return Ok(Val::Undef),
                    (Val::Num(x), Val::Num(y)) => x.partial_cmp(y),
                    (Val::Str(x), Val::Str(y)) => Some(x.cmp(y)),
                    _ => {
                        return Err(Error::new(
                            "T2009",
                            format!("{op} cannot compare a number with a string"),
                        ))
                    }
                };
                let Some(o) = order else {
                    return Ok(Val::Bool(false));
                };
                Val::Bool(match op {
                    "<" => o.is_lt(),
                    ">" => o.is_gt(),
                    "<=" => o.is_le(),
                    _ => o.is_ge(),
                })
            }
            "in" => {
                if l.is_undef() || r.is_undef() {
                    return Ok(Val::Bool(false));
                }
                self.tick(r.items().len() as u64)?;
                Val::Bool(
                    !matches!(l, Val::Arr(_) | Val::Obj(_))
                        && r.items().iter().any(|v| deep_eq(v, &l)),
                )
            }
            "&" => {
                let mut s = funcs::stringify(&l, false)?.unwrap_or_default();
                s.push_str(&funcs::stringify(&r, false)?.unwrap_or_default());
                self.charge(s.len() as u64 / 16 + 1)?;
                Val::str(s)
            }
            other => return Err(Error::new("S0204", format!("unknown operator {other}"))),
        })
    }

    fn range(&mut self, a: &Val, b: &Val) -> Result<Val, Error> {
        let int = |v: &Val, code| match v {
            Val::Undef => Ok(None),
            Val::Num(n) if n.fract() == 0.0 => Ok(Some(*n)),
            _ => Err(Error::new(code, "a range needs integers")),
        };
        let (a, b) = (int(a, "T2003")?, int(b, "T2004")?);
        let (Some(a), Some(b)) = (a, b) else {
            return Ok(Val::Undef);
        };
        if a > b {
            return Ok(Val::Undef);
        }
        let n = b - a + 1.0;
        if n > 1e7 {
            return Err(Error::new(
                "D2014",
                "a range holds at most 10000000 numbers",
            ));
        }
        self.charge(n as u64)?;
        Val::seq((0..n as u64).map(|i| Val::Num(a + i as f64)).collect())
    }

    fn transform(
        &mut self,
        target: &Val,
        pattern: &Node,
        update: &Node,
        delete: Option<&Node>,
        env: usize,
    ) -> Result<Val, Error> {
        if target.is_undef() {
            return Ok(Val::Undef);
        }
        if !matches!(target, Val::Obj(_) | Val::Arr(_)) {
            return Err(Error::new(
                "T0410",
                "a transform needs an object or an array",
            ));
        }
        let matches = self.evaluate(pattern, target, env)?;
        // Changes are worked out against the original, then applied to a copy.
        let mut changes = Changes::new();
        for m in matches.items() {
            let Val::Obj(o) = m else { continue };
            let patch = self.evaluate(update, m, env)?;
            let set = match &patch {
                Val::Undef => Vec::new(),
                Val::Obj(p) => p.entries.clone(),
                _ => {
                    return Err(Error::new(
                        "T2011",
                        "a transform's update must be an object",
                    ))
                }
            };
            let mut remove = Vec::new();
            if let Some(d) = delete {
                let d = self.evaluate(d, m, env)?;
                for name in d.items() {
                    match name {
                        Val::Str(s) => remove.push(s.clone()),
                        _ => {
                            return Err(Error::new("T2012", "a transform's delete must be strings"))
                        }
                    }
                }
            }
            changes.insert(Rc::as_ptr(o) as usize, (set, remove));
        }
        self.rebuild(target, &changes)
    }

    fn rebuild(&mut self, v: &Val, changes: &Changes) -> Result<Val, Error> {
        self.charge(1)?;
        Ok(match v {
            Val::Arr(a) => {
                let items = a
                    .items
                    .iter()
                    .map(|i| self.rebuild(i, changes))
                    .collect::<Result<_, _>>()?;
                Arr::build(items, a.seq, a.keep, a.cons)?
            }
            Val::Obj(o) => {
                let mut entries = Vec::with_capacity(o.entries.len());
                for (k, v) in &o.entries {
                    entries.push((k.clone(), self.rebuild(v, changes)?));
                }
                if let Some((set, remove)) = changes.get(&(Rc::as_ptr(o) as usize)) {
                    for (k, v) in set {
                        match entries.iter_mut().find(|e| e.0 == *k) {
                            Some(e) => e.1 = v.clone(),
                            None => entries.push((k.clone(), v.clone())),
                        }
                    }
                    entries.retain(|e| !remove.contains(&e.0));
                }
                Val::object(entries)?
            }
            v => v.clone(),
        })
    }
}

fn set_bind(binds: &mut Vec<(Rc<str>, Val)>, name: &str, value: Val) {
    match binds.iter_mut().find(|b| &*b.0 == name) {
        Some(b) => b.1 = value,
        None => binds.push((Rc::from(name), value)),
    }
}

fn index_tuples(stream: &mut [Tuple], name: &str) {
    for (i, t) in stream.iter_mut().enumerate() {
        set_bind(&mut t.binds, name, Val::Num(i as f64));
    }
}
