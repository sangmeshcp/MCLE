//! `mcle tf deps`: dependencies inside and between applied Terraform states.
//!
//! Terraform rejects a cycle inside one configuration. It cannot see one that runs through two
//! states, nor a resource that uses another's ID without depending on it.
//! No output holds an attribute value, only addresses and attribute names: states hold secrets.

use crate::tf_check::{render_junit, StepResult};
use clap::Parser;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

const ID_KEYS: [&str; 4] = ["id", "arn", "self_link", "crn"];

#[derive(Parser, Debug, Clone)]
#[command(
    name = "mcle tf deps",
    about = "Check dependencies inside and between applied Terraform states"
)]
pub struct DepsArgs {
    /// A state: `terraform state pull` output, or `terraform show -json` of a state or plan
    /// (repeatable). NAME defaults to the file name.
    #[arg(long = "tfstate", value_name = "[NAME=]FILE", required = true)]
    pub states: Vec<String>,
    /// The configuration of state NAME, in an initialized directory (repeatable).
    #[arg(long = "config", value_name = "NAME=DIR")]
    pub configs: Vec<String>,
    /// Also fail on dependencies that the configuration declares and the state does not have yet.
    #[arg(long)]
    pub exact: bool,
    /// Accept findings: KIND, or KIND:STATE/ADDRESS for one resource (repeatable).
    #[arg(long, value_name = "KIND[:STATE/ADDRESS]")]
    pub allow: Vec<String>,
    /// Write `tf-deps.json` and `tf-deps.xml` (JUnit) here.
    #[arg(long)]
    pub artifacts_dir: Option<PathBuf>,
    /// The Terraform binary that reads `--config` directories.
    #[arg(long)]
    pub terraform: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Cycle,
    StackCycle,
    ManagedTwice,
    Undeclared,
    Dropped,
    NotApplied,
}

impl Kind {
    const ALL: [Self; 6] = [
        Self::Cycle,
        Self::StackCycle,
        Self::ManagedTwice,
        Self::Undeclared,
        Self::Dropped,
        Self::NotApplied,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Cycle => "cycle",
            Self::StackCycle => "stack-cycle",
            Self::ManagedTwice => "managed-twice",
            Self::Undeclared => "undeclared",
            Self::Dropped => "dropped",
            Self::NotApplied => "not-applied",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Finding {
    pub kind: Kind,
    /// `STATE` or `STATE/ADDRESS`.
    pub subject: String,
    pub message: String,
}

#[derive(Debug, Default)]
struct Resource {
    managed: bool,
    instances: Vec<Value>,
    /// Everything it depended on, directly or not, when it was applied.
    deps: Option<BTreeSet<String>>,
}

#[derive(Debug, Default)]
pub struct Stack {
    name: String,
    resources: BTreeMap<String, Resource>,
    outputs: Map<String, Value>,
}

/// An address without instance keys: `module.a["x"].t.n[0]` is `module.a.t.n`.
fn config_address(addr: &str) -> String {
    let (mut out, mut depth, mut quoted, mut escaped) = (String::new(), 0u32, false, false);
    for c in addr.chars() {
        if quoted {
            quoted = escaped || c != '"';
            escaped = c == '\\' && !escaped;
            continue;
        }
        match c {
            '"' if depth > 0 => quoted = true,
            '[' => depth += 1,
            ']' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

fn addresses(v: &Value) -> BTreeSet<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(config_address)
        .collect()
}

fn output_values(v: &Value) -> Map<String, Value> {
    v.as_object()
        .into_iter()
        .flatten()
        .map(|(k, o)| (k.clone(), o["value"].clone()))
        .collect()
}

fn add(
    stack: &mut Stack,
    address: String,
    managed: bool,
    value: Value,
    deps: Option<BTreeSet<String>>,
) {
    let r = stack.resources.entry(address).or_default();
    r.managed = managed;
    r.instances.push(value);
    if let Some(d) = deps {
        r.deps.get_or_insert_with(BTreeSet::new).extend(d);
    }
}

fn shown_resources<'a>(module: &'a Value, out: &mut Vec<&'a Value>) {
    out.extend(module["resources"].as_array().into_iter().flatten());
    for child in module["child_modules"].as_array().into_iter().flatten() {
        shown_resources(child, out);
    }
}

pub fn parse_state(name: &str, doc: &Value) -> Result<Stack, String> {
    let mut stack = Stack {
        name: name.to_string(),
        ..Stack::default()
    };
    if doc["encrypted_data"].is_string() {
        return Err("the state is encrypted; use `tofu show -json`".into());
    }
    if doc["version"] == 4 {
        stack.outputs = output_values(&doc["outputs"]);
        for r in doc["resources"].as_array().into_iter().flatten() {
            let managed = r["mode"] != "data";
            let (Some(kind), Some(label)) = (r["type"].as_str(), r["name"].as_str()) else {
                return Err("a resource has no type or name".into());
            };
            let module = r["module"].as_str().map(config_address);
            let address = format!(
                "{}{}{kind}.{label}",
                module.map(|m| m + ".").unwrap_or_default(),
                if managed { "" } else { "data." },
            );
            for i in r["instances"].as_array().into_iter().flatten() {
                if i["deposed"].is_string() {
                    continue;
                }
                let deps = addresses(&i["dependencies"]);
                add(
                    &mut stack,
                    address.clone(),
                    managed,
                    i["attributes"].clone(),
                    Some(deps),
                );
            }
        }
        return Ok(stack);
    }
    if !doc["format_version"].is_string() {
        return Err("not a version 4 state or `terraform show -json` output".into());
    }
    let prior = if doc["planned_values"].is_object() {
        &doc["prior_state"]["values"]
    } else {
        &doc["values"]
    };
    let mut applied = Vec::new();
    shown_resources(&prior["root_module"], &mut applied);
    let planned_outputs = &doc["planned_values"]["outputs"];
    stack.outputs = output_values(if planned_outputs.is_object() {
        planned_outputs
    } else {
        &prior["outputs"]
    });
    let address = |r: &Value| r["address"].as_str().map(config_address);
    let mut planned = Vec::new();
    shown_resources(&doc["planned_values"]["root_module"], &mut planned);
    let kept: BTreeSet<String> = planned.iter().filter_map(|r| address(r)).collect();
    for r in applied {
        let Some(a) = address(r) else { continue };
        let managed = r["mode"] != "data";
        if managed && doc["planned_values"].is_object() {
            if kept.contains(&a) {
                let entry = stack.resources.entry(a).or_default();
                entry.managed = true;
                entry
                    .deps
                    .get_or_insert_with(BTreeSet::new)
                    .extend(addresses(&r["depends_on"]));
            }
            continue;
        }
        let deps = Some(addresses(&r["depends_on"]));
        add(&mut stack, a, managed, r["values"].clone(), deps);
    }
    for r in planned {
        if let Some(a) = address(r) {
            add(
                &mut stack,
                a,
                r["mode"] != "data",
                r["values"].clone(),
                None,
            );
        }
    }
    Ok(stack)
}

/// The dependency graph of a configuration, from `terraform graph -type=plan`.
#[derive(Debug, Default)]
pub struct Graph {
    edges: BTreeMap<String, BTreeSet<String>>,
}

impl Graph {
    pub fn parse(dot: &str) -> Self {
        let mut g = Self::default();
        for line in dot.lines() {
            let line = line.trim();
            if let Some((from, to)) = line.split_once("\" -> \"") {
                let to = to.trim_end_matches(';').trim_end_matches('"');
                g.edges
                    .entry(node(from.trim_start_matches('"')))
                    .or_default()
                    .insert(node(to));
            } else if let Some((name, _)) = line
                .strip_prefix('"')
                .and_then(|l| l.split_once("\" [label"))
            {
                g.edges.entry(node(name)).or_default();
            }
        }
        g
    }

    /// Everything `from` needs. `providers` includes what its provider configuration needs, which
    /// Terraform does not record in the state.
    fn closure(&self, from: &str, providers: bool) -> BTreeSet<String> {
        let (mut seen, mut todo) = (BTreeSet::new(), vec![from]);
        while let Some(n) = todo.pop() {
            for next in self.edges.get(n).into_iter().flatten() {
                if (providers || !next.contains("provider[")) && seen.insert(next.clone()) {
                    todo.push(next);
                }
            }
        }
        seen
    }
}

fn node(quoted: &str) -> String {
    let n = quoted.replace("\\\"", "\"");
    let n = n.strip_prefix("[root] ").unwrap_or(&n);
    n.strip_suffix(" (expand)").unwrap_or(n).to_string()
}

fn read_graph(terraform: &str, dir: &Path) -> Result<Result<Graph, String>, String> {
    let out = Command::new(terraform)
        .args(["graph", "-type=plan"])
        .current_dir(dir)
        .env("CHECKPOINT_DISABLE", "1")
        .env("NO_COLOR", "1")
        .output()
        .map_err(|e| format!("running {terraform}: {e}"))?;
    if out.status.success() {
        return Ok(Ok(Graph::parse(&String::from_utf8_lossy(&out.stdout))));
    }
    let text = plain(&String::from_utf8_lossy(&out.stderr));
    match text.split_once("Cycle:") {
        Some((_, members)) => Ok(Err(members
            .split([',', ' '])
            .filter(|m| !m.is_empty() && *m != "(expand)")
            .collect::<Vec<_>>()
            .join(", "))),
        None => Err(format!("terraform graph: {text}")),
    }
}

/// Terraform's boxed, coloured error as one line.
fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => while chars.next().is_some_and(|c| c != 'm') {},
            '╷' | '│' | '╵' | '\n' => out.push(' '),
            _ => out.push(c),
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether a value can only mean one resource. Names and account numbers can mean several.
fn identifies(value: &str) -> bool {
    let digits = value.chars().filter(char::is_ascii_digit).count();
    ["arn:", "crn:", "ocid1.", "/subscriptions/", "https://"]
        .iter()
        .any(|p| value.starts_with(p))
        || [(8, 4), (12, 2), (20, 1)]
            .iter()
            .any(|(len, min)| value.len() >= *len && digits >= *min && digits < value.len())
}

fn strings<'a>(v: &'a Value, path: &str, out: &mut Vec<(String, &'a str)>) {
    match v {
        Value::String(s) => out.push((path.to_string(), s)),
        Value::Array(a) => a.iter().for_each(|x| strings(x, path, out)),
        Value::Object(o) => {
            for (k, x) in o {
                let p = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                strings(x, &p, out);
            }
        }
        _ => {}
    }
}

/// What one string may refer to, each as a list to try in order: the string itself, and each ARN
/// inside it with its parents (`arn:aws:s3:::b/*` also means `arn:aws:s3:::b`).
fn references(s: &str) -> Vec<Vec<&str>> {
    let mut out = vec![vec![s]];
    for (at, _) in s.match_indices("arn:") {
        let rest = &s[at..];
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | '\\'))
            .unwrap_or(rest.len());
        let mut arn = &rest[..end];
        let mut tries = vec![arn];
        while let Some(cut) = arn.rfind(['/', ':']) {
            arn = &arn[..cut];
            tries.push(arn);
        }
        out.push(tries);
    }
    out
}

type Node = (usize, String);

/// A resource that holds another's identifier, and the attribute that holds it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Use {
    from: Node,
    to: Node,
    attribute: String,
}

fn owners(stacks: &[Stack]) -> (BTreeMap<String, Node>, Vec<Finding>) {
    let mut all: BTreeMap<&str, BTreeSet<(bool, Node)>> = BTreeMap::new();
    for (i, s) in stacks.iter().enumerate() {
        for (addr, r) in s.resources.iter().filter(|(_, r)| r.managed) {
            for v in &r.instances {
                for key in ID_KEYS {
                    if let Some(id) = v[key].as_str().filter(|id| identifies(id)) {
                        all.entry(id)
                            .or_default()
                            .insert((key == "id", (i, addr.clone())));
                    }
                }
            }
        }
    }
    let kind = |addr: &str| addr.rsplit('.').nth(1).unwrap_or_default().to_string();
    let (mut out, mut twice) = (BTreeMap::new(), BTreeSet::new());
    for (id, found) in all {
        let nodes: BTreeSet<&Node> = found.iter().map(|(_, n)| n).collect();
        for a in &nodes {
            for b in nodes
                .iter()
                .filter(|b| b.0 > a.0 && kind(&b.1) == kind(&a.1))
            {
                twice.insert(Finding {
                    kind: Kind::ManagedTwice,
                    subject: format!("{}/{}", stacks[a.0].name, a.1),
                    message: format!("is also managed as {}/{}", stacks[b.0].name, b.1),
                });
            }
        }
        // Sub-resources (bucket versioning, for example) reuse their parent's ID, not its ARN.
        let own: BTreeSet<&Node> = found.iter().filter(|(id, _)| !id).map(|(_, n)| n).collect();
        let pick = if own.is_empty() { &nodes } else { &own };
        if let (1, Some(n)) = (pick.len(), pick.first()) {
            out.insert(id.to_string(), (*n).clone());
        }
    }
    (out, twice.into_iter().collect())
}

fn uses(stacks: &[Stack], owners: &BTreeMap<String, Node>) -> BTreeSet<Use> {
    let mut out = BTreeSet::new();
    for (i, s) in stacks.iter().enumerate() {
        for (addr, r) in &s.resources {
            let from = (i, addr.clone());
            for v in &r.instances {
                let mut found = Vec::new();
                strings(v, "", &mut found);
                for (attribute, text) in found {
                    let own = ID_KEYS.contains(&attribute.as_str()) || attribute == "tags_all";
                    if r.managed && own {
                        continue;
                    }
                    for to in references(text)
                        .iter()
                        .filter_map(|tries| tries.iter().find_map(|t| owners.get(*t)))
                        .filter(|to| **to != from)
                    {
                        out.insert(Use {
                            from: from.clone(),
                            to: to.clone(),
                            attribute: attribute.clone(),
                        });
                    }
                }
            }
        }
    }
    out
}

/// The uses whose two ends are both used by some other managed resource, `except` uses aside.
fn attached_links<'a>(
    stacks: &[Stack],
    all: &'a BTreeSet<Use>,
    except: &BTreeSet<&Use>,
) -> BTreeSet<&'a Use> {
    let mut by_user: BTreeMap<&Node, BTreeSet<&Node>> = BTreeMap::new();
    for u in all.iter().filter(|u| !except.contains(u)) {
        if stacks[u.from.0].resources[&u.from.1].managed {
            by_user.entry(&u.from).or_default().insert(&u.to);
        }
    }
    let both = |u: &Use| {
        by_user.iter().any(|(n, to)| {
            **n != u.from && **n != u.to && to.contains(&u.from) && to.contains(&u.to)
        })
    };
    all.iter().filter(|u| both(u)).collect()
}

/// Members of each group of nodes that reach each other.
fn cycles(edges: &BTreeMap<usize, BTreeSet<usize>>, n: usize) -> Vec<Vec<usize>> {
    let reach = |from: usize| {
        let (mut seen, mut todo) = (BTreeSet::new(), vec![from]);
        while let Some(x) = todo.pop() {
            for &y in edges.get(&x).into_iter().flatten() {
                if seen.insert(y) {
                    todo.push(y);
                }
            }
        }
        seen
    };
    let reached: Vec<BTreeSet<usize>> = (0..n).map(reach).collect();
    let mut done = BTreeSet::new();
    let mut out = Vec::new();
    for i in 0..n {
        if !reached[i].contains(&i) || !done.insert(i) {
            continue;
        }
        let group: Vec<usize> = (i..n)
            .filter(|&j| reached[i].contains(&j) && reached[j].contains(&i))
            .collect();
        done.extend(&group);
        out.push(group);
    }
    out
}

#[derive(Debug, Default)]
pub struct Report {
    pub findings: Vec<Finding>,
    /// States in the order they can be applied from nothing; empty when there is a cycle.
    pub order: Vec<String>,
    /// `(from, to, how)` between states.
    pub links: BTreeSet<(String, String, String)>,
    /// Links left out because a third resource made them.
    pub attached: BTreeSet<String>,
}

pub fn analyse(stacks: &[Stack], graphs: &BTreeMap<String, Result<Graph, String>>) -> Report {
    let mut report = Report::default();
    let (owners, twice) = owners(stacks);
    report.findings.extend(twice);
    let label = |n: &Node| format!("{}/{}", stacks[n.0].name, n.1);

    let all = uses(stacks, &owners);
    // A rule or policy resource that names both ends writes one into the other. A link that was
    // written that way is no evidence about a further one.
    let written = attached_links(stacks, &all, &BTreeSet::new());
    let attached = attached_links(stacks, &all, &written);

    let mut edges: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
    for u in &all {
        if attached.contains(u) {
            if u.from.0 != u.to.0 {
                report.attached.insert(format!(
                    "{} holds {} in {}",
                    label(&u.from),
                    label(&u.to),
                    u.attribute
                ));
            }
            continue;
        }
        let (s, t) = (&stacks[u.from.0], &stacks[u.to.0]);
        if u.from.0 != u.to.0 {
            edges.entry(u.from.0).or_default().insert(u.to.0);
            report.links.insert((
                s.name.clone(),
                t.name.clone(),
                format!("{} uses {} in {}", u.from.1, label(&u.to), u.attribute),
            ));
            continue;
        }
        let needs = |a: &str| -> Option<BTreeSet<String>> {
            match graphs.get(&s.name) {
                Some(Ok(g)) => g.edges.contains_key(a).then(|| g.closure(a, true)),
                _ => s.resources[a].deps.clone(),
            }
        };
        let managed = s.resources[&u.from.1].managed;
        let (Some(a), Some(b)) = (needs(&u.from.1), needs(&u.to.1)) else {
            continue;
        };
        if managed && !a.contains(&u.to.1) && !b.contains(&u.from.1) {
            report.findings.push(Finding {
                kind: Kind::Undeclared,
                subject: label(&u.from),
                message: format!(
                    "uses {} in {} but does not depend on it",
                    u.to.1, u.attribute
                ),
            });
        }
    }

    for (i, s) in stacks.iter().enumerate() {
        for (addr, r) in &s.resources {
            if !addr.contains("terraform_remote_state.") {
                continue;
            }
            for v in &r.instances {
                let read = match &v["outputs"] {
                    o if o["type"].is_array() && o["value"].is_object() => &o["value"],
                    o => o,
                };
                let Some(read) = read.as_object() else {
                    continue;
                };
                for (j, t) in stacks.iter().enumerate() {
                    let same = |(k, v): (&String, &Value)| {
                        t.outputs.get(k) == Some(v) && !v.is_boolean() && *v != json!("")
                    };
                    let known = read.keys().all(|k| t.outputs.contains_key(k));
                    if i != j && known && read.iter().any(same) {
                        edges.entry(i).or_default().insert(j);
                        report.links.insert((
                            s.name.clone(),
                            t.name.clone(),
                            format!("{addr} reads the outputs of {}", t.name),
                        ));
                    }
                }
            }
        }
    }

    let groups = cycles(&edges, stacks.len());
    for g in &groups {
        let names: Vec<&str> = g.iter().map(|&i| stacks[i].name.as_str()).collect();
        let via: Vec<String> = report
            .links
            .iter()
            .filter(|(a, b, _)| names.contains(&a.as_str()) && names.contains(&b.as_str()))
            .map(|(a, b, how)| format!("{a} needs {b}: {how}"))
            .collect();
        report.findings.push(Finding {
            kind: Kind::StackCycle,
            subject: names.join(", "),
            message: format!(
                "need each other, so none can be applied first\n    {}",
                via.join("\n    ")
            ),
        });
    }
    if groups.is_empty() {
        let mut left: Vec<usize> = (0..stacks.len()).collect();
        while !left.is_empty() {
            let ready = left.iter().position(|i| {
                edges
                    .get(i)
                    .is_none_or(|e| e.iter().all(|j| !left.contains(j)))
            });
            let Some(p) = ready else { break };
            report.order.push(stacks[left.remove(p)].name.clone());
        }
    }

    for s in stacks {
        match graphs.get(&s.name) {
            Some(Ok(g)) => compare(s, g, &mut report.findings),
            Some(Err(members)) => report.findings.push(Finding {
                kind: Kind::Cycle,
                subject: s.name.clone(),
                message: format!("the configuration has a cycle: {members}"),
            }),
            None => {}
        }
    }
    report.findings.sort();
    report.findings.dedup();
    report
}

/// The dependencies recorded at the last apply against those the configuration declares now.
fn compare(s: &Stack, g: &Graph, out: &mut Vec<Finding>) {
    let both = |a: &String| {
        g.edges.contains_key(a)
            && s.resources
                .get(a)
                .is_some_and(|r| r.managed && !r.instances.is_empty())
    };
    for (addr, r) in s.resources.iter().filter(|(a, _)| both(a)) {
        let Some(applied) = &r.deps else { continue };
        let (declared, wide) = (g.closure(addr, false), g.closure(addr, true));
        let mut finding = |kind, message| {
            out.push(Finding {
                kind,
                subject: format!("{}/{addr}", s.name),
                message,
            });
        };
        for d in applied.iter().filter(|d| both(d) && !wide.contains(*d)) {
            finding(
                Kind::Dropped,
                format!("was applied after {d}; the configuration no longer says so"),
            );
        }
        for d in declared
            .iter()
            .filter(|d| both(d) && *d != addr && !applied.contains(*d))
        {
            finding(
                Kind::NotApplied,
                format!("depends on {d} in the configuration, but was applied without it"),
            );
        }
    }
}

fn named(arg: &str) -> Result<(String, PathBuf), String> {
    if let Some((name, path)) = arg.split_once('=') {
        if !name.is_empty() && !name.contains(['/', '\\']) {
            return Ok((name.to_string(), PathBuf::from(path)));
        }
    }
    let path = PathBuf::from(arg);
    match path.file_stem().and_then(|s| s.to_str()) {
        Some(stem) => Ok((stem.to_string(), path)),
        None => Err(format!("`{arg}` is not NAME=FILE")),
    }
}

fn load(opts: &DepsArgs, terraform: &str) -> Result<Report, String> {
    let mut stacks: Vec<Stack> = Vec::new();
    for arg in &opts.states {
        let (name, path) = named(arg)?;
        if stacks.iter().any(|s| s.name == name) {
            return Err(format!("two states are called `{name}`; use NAME=FILE"));
        }
        let raw = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        // serde's message could quote a value from the state.
        let doc = serde_json::from_slice(&raw)
            .map_err(|e| format!("{}: not JSON (line {})", path.display(), e.line()))?;
        stacks.push(parse_state(&name, &doc).map_err(|e| format!("{}: {e}", path.display()))?);
    }
    let mut graphs = BTreeMap::new();
    for arg in &opts.configs {
        let (name, dir) = arg
            .split_once('=')
            .ok_or_else(|| format!("--config `{arg}` is not NAME=DIR"))?;
        if !stacks.iter().any(|s| s.name == name) {
            return Err(format!("--config `{name}` has no --tfstate"));
        }
        let graph = read_graph(terraform, Path::new(dir)).map_err(|e| format!("{dir}: {e}"))?;
        graphs.insert(name.to_string(), graph);
    }
    for a in &opts.allow {
        let kind = a.split(':').next().unwrap_or_default();
        if !Kind::ALL.iter().any(|k| k.name() == kind) {
            let kinds: Vec<_> = Kind::ALL.iter().map(|k| k.name()).collect();
            return Err(format!(
                "--allow `{a}`: expected one of {}",
                kinds.join(", ")
            ));
        }
    }
    Ok(analyse(&stacks, &graphs))
}

fn fails(f: &Finding, opts: &DepsArgs) -> bool {
    let (kind, one) = (f.kind.name(), format!("{}:{}", f.kind.name(), f.subject));
    (f.kind != Kind::NotApplied || opts.exact) && !opts.allow.iter().any(|a| a == kind || *a == one)
}

fn write_reports(dir: &Path, report: &Report, opts: &DepsArgs) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let findings: Vec<Value> = report
        .findings
        .iter()
        .map(|f| {
            json!({"kind": f.kind.name(), "subject": f.subject, "message": f.message, "fails": fails(f, opts)})
        })
        .collect();
    let links: Vec<Value> = report
        .links
        .iter()
        .map(|(a, b, how)| json!({"from": a, "to": b, "how": how}))
        .collect();
    let doc = json!({
        "passed": !report.findings.iter().any(|f| fails(f, opts)),
        "apply_order": report.order,
        "links": links,
        "ignored_links": report.attached,
        "findings": findings,
    });
    std::fs::write(dir.join("tf-deps.json"), serde_json::to_vec_pretty(&doc)?)?;
    let steps: Vec<StepResult> = Kind::ALL
        .iter()
        .map(|k| {
            let failed: Vec<String> = report
                .findings
                .iter()
                .filter(|f| f.kind == *k && fails(f, opts))
                .map(|f| format!("{}: {}", f.subject, f.message))
                .collect();
            StepResult {
                name: k.name().into(),
                passed: failed.is_empty(),
                duration_ms: 0,
                message: Some(failed.join("\n")),
            }
        })
        .collect();
    std::fs::write(
        dir.join("tf-deps.xml"),
        render_junit("mcle-tf-deps", "mcle.tf.deps", &steps),
    )
}

/// The exit status: 0, 1 for findings, or `Err` for bad input.
pub fn run(opts: &DepsArgs, terraform: &str) -> Result<u8, String> {
    let report = load(opts, terraform)?;
    for f in &report.findings {
        let mark = if fails(f, opts) { "FAIL" } else { "note" };
        println!("{mark} {}: {} {}", f.kind.name(), f.subject, f.message);
    }
    if report.order.len() > 1 {
        println!("Apply order: {}", report.order.join(", "));
    }
    if !report.attached.is_empty() {
        println!(
            "{} link(s) between states ignored: a third resource made them (see tf-deps.json)",
            report.attached.len()
        );
    }
    if let Some(dir) = &opts.artifacts_dir {
        write_reports(dir, &report, opts).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let failed = report.findings.iter().filter(|f| fails(f, opts)).count();
    println!("{} state(s), {failed} problem(s)", opts.states.len());
    Ok(u8::from(failed > 0))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn resource(address: &str, attributes: Value, deps: &[&str]) -> Value {
        let mut parts: Vec<&str> = address.split('.').collect();
        let (name, kind) = (parts.pop().unwrap(), parts.pop().unwrap());
        let data = parts.pop().is_some();
        json!({"mode": if data { "data" } else { "managed" }, "type": kind, "name": name,
            "instances": [{"attributes": attributes, "dependencies": deps}]})
    }

    fn stack(name: &str, outputs: Value, resources: Vec<Value>) -> Stack {
        let doc = json!({"version": 4, "outputs": outputs, "resources": resources});
        parse_state(name, &doc).unwrap()
    }

    fn found(r: &Report) -> Vec<(Kind, &str)> {
        r.findings
            .iter()
            .map(|f| (f.kind, f.subject.as_str()))
            .collect()
    }

    fn check(stacks: &[Stack]) -> Report {
        analyse(stacks, &BTreeMap::new())
    }

    const VPC: &str = "vpc-0a1b2c3d4e";
    const SG: &str = "sg-0a1b2c3d4e";

    #[test]
    fn addresses_lose_their_instance_keys() {
        for (given, want) in [
            ("a.b", "a.b"),
            ("module.m[0].a.b[1]", "module.m.a.b"),
            (r#"module.m["x.y]z"].a.b["q\"]"]"#, "module.m.a.b"),
        ] {
            assert_eq!(config_address(given), want);
        }
    }

    #[test]
    fn only_distinctive_values_identify_a_resource() {
        for id in [
            VPC,
            "sg-rrxnajn3jxnfsmrvq",
            "arn:aws:s3:::logs",
            "/subscriptions/s/x",
        ] {
            assert!(identifies(id), "{id}");
        }
        for name in ["us-east-1", "000000000000", "my-application-logs", "app-v2"] {
            assert!(!identifies(name), "{name}");
        }
    }

    #[test]
    fn states_are_ordered_by_what_they_use() {
        let app = stack(
            "app",
            json!({}),
            vec![resource("aws_subnet.s", json!({"vpc_id": VPC}), &[])],
        );
        let net = stack(
            "net",
            json!({}),
            vec![resource("aws_vpc.v", json!({"id": VPC}), &[])],
        );
        let r = check(&[app, net]);
        assert_eq!(found(&r), []);
        assert_eq!(r.order, ["net", "app"]);
    }

    #[test]
    fn a_cycle_between_states_is_found_through_ids_and_remote_state() {
        let out = json!({"vpc": {"value": VPC, "type": "string"}});
        let net = stack(
            "net",
            out,
            vec![
                resource("aws_vpc.v", json!({"id": VPC}), &[]),
                resource("aws_lb.l", json!({"security_groups": [SG]}), &[]),
            ],
        );
        let remote =
            json!({"outputs": {"value": {"vpc": VPC}, "type": ["object", {"vpc": "string"}]}});
        let app = stack(
            "app",
            json!({}),
            vec![
                resource("data.terraform_remote_state.net", remote, &[]),
                resource("aws_security_group.a", json!({"id": SG}), &[]),
            ],
        );
        let r = check(&[net, app]);
        assert_eq!(found(&r), [(Kind::StackCycle, "net, app")]);
        assert!(r.order.is_empty());
        assert!(
            !r.findings[0].message.contains(VPC),
            "{}",
            r.findings[0].message
        );
    }

    #[test]
    fn a_link_written_by_a_rule_resource_is_not_a_dependency() {
        let net = stack(
            "net",
            json!({}),
            vec![
                resource("aws_vpc.v", json!({"id": VPC}), &[]),
                resource(
                    "aws_security_group.n",
                    json!({"id": "sg-0999999999", "vpc_id": VPC, "ingress": [{"security_groups": [SG]}]}),
                    &["aws_vpc.v"],
                ),
            ],
        );
        let app = stack(
            "app",
            json!({}),
            vec![
                resource(
                    "aws_security_group.a",
                    json!({"id": SG, "vpc_id": VPC}),
                    &[],
                ),
                resource(
                    "aws_security_group_rule.r",
                    json!({"security_group_id": "sg-0999999999", "source_security_group_id": SG}),
                    &["aws_security_group.a"],
                ),
            ],
        );
        let r = check(&[net, app]);
        assert_eq!(found(&r), []);
        assert_eq!(r.order, ["net", "app"]);
        let ignored: Vec<_> = r.attached.iter().collect();
        assert_eq!(ignored.len(), 1, "{ignored:?}");
        assert!(ignored[0].starts_with("net/aws_security_group.n holds app/"));
    }

    #[test]
    fn an_id_used_without_a_dependency_is_reported() {
        let arn = "arn:aws:s3:::logs";
        let policy = format!(r#"{{"Resource":["{arn}/*","arn:aws:s3:::logs-old"]}}"#);
        let s = |deps: &[&str]| {
            stack(
                "app",
                json!({}),
                vec![
                    resource("aws_s3_bucket.b", json!({"id": "logs", "arn": arn}), &[]),
                    resource("aws_iam_policy.p", json!({"policy": policy}), deps),
                ],
            )
        };
        assert_eq!(
            found(&check(&[s(&[])])),
            [(Kind::Undeclared, "app/aws_iam_policy.p")]
        );
        assert_eq!(found(&check(&[s(&["aws_s3_bucket.b"])])), []);
    }

    #[test]
    fn a_resource_in_two_states_is_reported() {
        let s = |n| {
            stack(
                n,
                json!({}),
                vec![resource("aws_vpc.v", json!({"id": VPC}), &[])],
            )
        };
        assert_eq!(
            found(&check(&[s("a"), s("b")])),
            [(Kind::ManagedTwice, "a/aws_vpc.v")]
        );
    }

    #[test]
    fn the_configuration_is_compared_with_the_last_apply() {
        let dot = r#"digraph {
            "[root] t.a (expand)" [label = "t.a", shape = "box"]
            "[root] t.b (expand)" -> "[root] local.x (expand)"
            "[root] local.x (expand)" -> "[root] t.a (expand)"
            "[root] t.c (expand)" -> "[root] provider[\"p/q\"]"
            "[root] provider[\"p/q\"]" -> "[root] t.a (expand)"
            "[root] t.d (expand)" [label = "t.d", shape = "box"]
        }"#;
        let s = stack(
            "app",
            json!({}),
            vec![
                resource("t.a", json!({}), &[]),
                resource("t.b", json!({}), &[]),
                resource("t.c", json!({}), &["t.a"]),
                resource("t.d", json!({}), &["t.a", "t.gone"]),
            ],
        );
        let graphs = BTreeMap::from([("app".to_string(), Ok(Graph::parse(dot)))]);
        assert_eq!(
            found(&analyse(&[s], &graphs)),
            [(Kind::Dropped, "app/t.d"), (Kind::NotApplied, "app/t.b")]
        );
    }

    #[test]
    fn a_plan_is_read_with_its_changes() {
        let r = |a: &str, v: Value, d: &[&str]| json!({"address": a, "mode": "managed", "values": v, "depends_on": d});
        let doc = json!({
            "format_version": "1.2",
            "prior_state": {"values": {"root_module": {"resources": [
                r("t.kept", json!({"x": "old"}), &["t.other"]),
                r("t.deleted", json!({}), &[]),
            ]}}},
            "planned_values": {"root_module": {"child_modules": [{"resources": [
                r("module.m[0].t.new", json!({}), &[]),
            ]}], "resources": [r("t.kept", json!({"x": "new"}), &[])]}},
        });
        let s = parse_state("p", &doc).unwrap();
        let names: Vec<_> = s.resources.keys().map(String::as_str).collect();
        assert_eq!(names, ["module.m.t.new", "t.kept"]);
        let kept = &s.resources["t.kept"];
        assert_eq!(kept.instances, [json!({"x": "new"})]);
        assert!(kept.deps.as_ref().unwrap().contains("t.other"));
    }

    #[test]
    fn other_documents_are_refused() {
        for doc in [
            json!({}),
            json!({"version": 3}),
            json!({"encrypted_data": "x"}),
        ] {
            assert!(parse_state("s", &doc).is_err(), "{doc}");
        }
    }
}
