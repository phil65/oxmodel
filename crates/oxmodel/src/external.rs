//! References that lead out of the document.
//!
//! This runs before the schemas are lowered. It loads what the references need, each document once,
//! and rewrites them to the form [`Document::resolve`](crate::document::Document::resolve) knows:
//! `#/pointer` in the document itself, `file.yaml#/pointer` in another one. The part before the `#`
//! is the *label* of a document: its path relative to the document itself, as far as the
//! references say it, or its URL.

use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

use indexmap::{IndexMap, IndexSet};
use serde_json::{Map, Value};

use crate::document::{declared_dialect, parse_value, percent_decode, unescape};
use crate::json_schema::{DATA, Dialect, Ids, NAMED};
use crate::uri;

/// Added to a `$ref` with siblings from a document with other rules than the main one: whether the
/// siblings count.
pub const SIBLINGS: &str = "x-oxmodel-ref-siblings";

/// References that only lead to the next one, in a row.
const MAX_HOPS: usize = 32;

/// A document that was referred to.
#[derive(Debug, Clone)]
pub struct Loaded {
    /// JSON or YAML.
    pub content: Vec<u8>,
    /// Where it was in the end, if that differs from where it was looked for (after redirects).
    pub location: Option<String>,
}

/// Why a document that was referred to is not there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadError {
    /// There is no such document.
    Missing,
    /// Something else, in words that fit into a warning.
    Failed(String),
}

/// Gets a document by its URI: `file:///...`, with nothing escaped but `%`, `#` and `?`, or a URL.
pub type Loader<'l> = dyn FnMut(&str) -> Result<Loaded, LoadError> + 'l;

/// A reference that leads nowhere. In the document, `#?` and its number stand for it: that is no
/// pointer, and so it can't be taken for a document that is there.
pub struct Unresolved {
    /// The reference as a warning has it.
    pub text: String,
    /// The object it is in.
    pub place: String,
    /// Whether the document is not there, rather than the place in it.
    pub external: bool,
    pub reason: Option<String>,
}

impl Unresolved {
    pub fn message(&self) -> String {
        let reference = &self.text;
        match &self.reason {
            Some(reason) => format!("external reference {reference:?} ({reason})"),
            None if self.external => format!("external reference {reference:?}"),
            None => format!("unresolvable reference {reference:?}"),
        }
    }
}

#[derive(Default)]
pub struct Links {
    /// The other documents by their label.
    pub files: HashMap<String, Value>,
    /// What is used as a schema in them, as references.
    pub schemas: Vec<String>,
    pub unresolved: Vec<Unresolved>,
}

/// What a value is: which of its keys are names, and what is in them.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Schema,
    Schemas,
    /// Any other object of OpenAPI, and maps of them.
    Object,
    Objects,
}

impl Kind {
    /// What the value of a key is; `None` if there are no references in it.
    fn inside(self, key: &str) -> Option<Self> {
        match self {
            Self::Schemas => Some(Self::Schema),
            Self::Objects => Some(Self::Object),
            _ if key.starts_with("x-") => None,
            Self::Schema if NAMED.contains(&key) => Some(Self::Schemas),
            Self::Schema => (!DATA.contains(&key) && key != "discriminator").then_some(self),
            Self::Object => match key {
                // `items`: parameters of Swagger 2.0.
                "schema" | "itemSchema" | "items" => Some(Self::Schema),
                "schemas" | "definitions" => Some(Self::Schemas),
                "example"
                | "examples"
                | "default"
                | "enum"
                | "links"
                | "security"
                | "securitySchemes"
                | "securityDefinitions" => None,
                "callbacks" | "content" | "encoding" | "headers" | "mediaTypes" | "parameters"
                | "pathItems" | "paths" | "requestBodies" | "responses" | "webhooks" => {
                    Some(Self::Objects)
                }
                _ => Some(self),
            },
        }
    }

    /// The same next to a `$ref`: what the reference replaces is not used.
    fn inside_reference(self, key: &str, siblings: bool, outermost: bool) -> Option<Self> {
        let used = match self {
            // A document can be a reference to one of its own definitions.
            Self::Schema => siblings || (outermost && matches!(key, "$defs" | "definitions")),
            // Bodies, responses and parameters have these. For paths, both sides count.
            Self::Object => !matches!(
                key,
                "content" | "headers" | "items" | "itemSchema" | "schema"
            ),
            _ => true,
        };
        used.then(|| self.inside(key)).flatten()
    }

    fn item(self) -> Self {
        match self {
            Self::Schemas => Self::Schema,
            Self::Objects => Self::Object,
            kind => kind,
        }
    }
}

struct Source {
    value: Value,
    /// Its URI; empty if it has none.
    location: String,
    label: String,
    dialect: Dialect,
    ids: Ids,
}

impl Source {
    /// Only documents from this computer may refer to files on it.
    fn is_local(&self) -> bool {
        uri::is_file(&self.location)
    }
}

/// A reference to follow.
struct Job {
    source: usize,
    /// Pointer of the object with the reference.
    place: String,
    /// The value of a `discriminator.mapping`, not a `$ref`.
    mapping: bool,
    reference: String,
    base: String,
    kind: Kind,
}

enum Outcome {
    Found(Place),
    /// Only a URL is left to try. It may turn out to be the `$id` of a file.
    Later,
    Failed(String, Failure),
}

struct Place {
    source: usize,
    pointer: String,
    /// What references are relative to there.
    base: String,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Failure {
    external: bool,
    reason: Option<String>,
}

impl Failure {
    fn new(reason: &str) -> Self {
        Self {
            external: true,
            reason: Some(reason.into()),
        }
    }
}

/// Why there is no document for a reference.
enum Absent {
    Later,
    Missing(String),
    Failed(String, Failure),
}

struct Linker<'l> {
    loader: Option<&'l mut Loader<'l>>,
    sources: Vec<Rc<Source>>,
    labels: HashSet<String>,
    /// Sources and pointers in them by URI.
    places: HashMap<String, (usize, String)>,
    failures: HashMap<String, Option<Failure>>,
    seen: HashSet<(*const Value, Kind)>,
    queue: VecDeque<Job>,
    later: VecDeque<Job>,
    links: Vec<(usize, String, String)>,
    schemas: IndexSet<String>,
    unresolved: IndexMap<(String, Failure), Unresolved>,
}

/// Load what a document refers to, and rewrite the references.
pub fn link<'l>(
    root: &mut Value,
    is_schema: bool,
    dialect: Dialect,
    location: &str,
    loader: Option<&'l mut Loader<'l>>,
) -> Links {
    if !leads_out(root) {
        return Links::default();
    }
    let mut linker = Linker {
        loader,
        sources: Vec::new(),
        labels: HashSet::new(),
        places: HashMap::new(),
        failures: HashMap::new(),
        seen: HashSet::new(),
        queue: VecDeque::new(),
        later: VecDeque::new(),
        links: Vec::new(),
        schemas: IndexSet::new(),
        unresolved: IndexMap::new(),
    };
    let location = if location.is_empty() {
        String::new()
    } else {
        uri::canonical(location)
    };
    linker.add(root.take(), dialect, location.clone(), String::new());
    let kind = if is_schema {
        Kind::Schema
    } else {
        Kind::Object
    };
    let main = Rc::clone(&linker.sources[0]);
    linker.walk(0, &main.value, kind, &location, &mut String::new());
    drop(main);
    linker.run();
    linker.finish(root)
}

/// Whether there is anything to do: usually not.
pub fn leads_out(value: &Value) -> bool {
    match value {
        Value::Object(map) => {
            let out = |value: &Value| value.as_str().is_some_and(|r| !r.starts_with('#'));
            map.iter().any(|(key, value)| match value {
                Value::String(_) => key == "$ref" && out(value),
                Value::Object(inner) => {
                    (key == "mapping" && inner.values().any(|v| out(v) && is_reference(v)))
                        || leads_out(value)
                }
                value => leads_out(value),
            })
        }
        Value::Array(items) => items.iter().any(leads_out),
        _ => false,
    }
}

/// Whether a value of `discriminator.mapping` is a reference and not the name of a component.
fn is_reference(value: &Value) -> bool {
    value.as_str().is_some_and(|text| {
        text.contains(['#', '/', '\\'])
            || [".json", ".yaml", ".yml"]
                .iter()
                .any(|end| text.ends_with(end))
    })
}

fn child(pointer: &str, token: &str) -> String {
    format!("{pointer}/{}", token.replace('~', "~0").replace('/', "~1"))
}

impl Linker<'_> {
    fn add(&mut self, value: Value, dialect: Dialect, location: String, label: String) -> usize {
        let index = self.sources.len();
        let ids = Ids::new(&value, dialect, &location);
        let mut places: Vec<_> = ids.places.iter().collect();
        places.sort();
        for (id, place) in places {
            let id = uri::canonical(id);
            // A document from the web can't take the place of a file.
            if !id.is_empty() && (uri::is_file(&location) || !uri::is_file(&id)) {
                self.places.entry(id).or_insert((index, place.clone()));
            }
        }
        self.labels.insert(label.clone());
        self.sources.push(Rc::new(Source {
            value,
            location,
            label,
            dialect,
            ids,
        }));
        index
    }

    // ---- finding references

    /// Queue the references in a value. `base` is what those next to it are relative to.
    fn walk(&mut self, source: usize, value: &Value, kind: Kind, base: &str, at: &mut String) {
        match value {
            Value::Object(map) => {
                if !self.seen.insert((std::ptr::from_ref(value), kind)) {
                    return;
                }
                let (base, _) = self.sources[source].ids.base(map, base);
                let job = |reference: &str, mapping| Job {
                    source,
                    place: at.clone(),
                    mapping,
                    reference: reference.into(),
                    base: base.clone(),
                    kind,
                };
                let is_reference = map.get("$ref").is_some_and(Value::is_string);
                if let Some(Value::String(reference)) = map.get("$ref") {
                    self.queue.push_back(job(reference, false));
                }
                let siblings = self.sources[source].dialect.siblings;
                if kind == Kind::Schema && (siblings || !is_reference) {
                    let mapped = self.mapped(source, map);
                    self.queue.extend(mapped.iter().map(|r| job(r, true)));
                }
                let outermost = at.is_empty();
                for (key, value) in map {
                    let inside = if is_reference {
                        kind.inside_reference(key, siblings, outermost)
                    } else {
                        kind.inside(key)
                    };
                    if let Some(kind) = inside {
                        let length = at.len();
                        *at = child(at, key);
                        self.walk(source, value, kind, &base, at);
                        at.truncate(length);
                    }
                }
            }
            Value::Array(items) => {
                for (i, item) in items.iter().enumerate() {
                    let length = at.len();
                    *at = child(at, &i.to_string());
                    self.walk(source, item, kind.item(), base, at);
                    at.truncate(length);
                }
            }
            _ => {}
        }
    }

    /// The schemas a discriminator names that nothing else has to refer to.
    fn mapped(&self, source: usize, schema: &Map<String, Value>) -> Vec<String> {
        let mapping = schema.get("discriminator").and_then(|d| d.get("mapping"));
        let values = mapping.and_then(Value::as_object).into_iter().flatten();
        let mut references = Vec::new();
        for (_, value) in values {
            let Some(text) = value.as_str() else { continue };
            // The components of the main document are generated anyway.
            let component = child("/components/schemas", text);
            if source != 0 && self.sources[source].value.pointer(&component).is_some() {
                references.push(format!("#{}", component.replace('%', "%25")));
            } else if is_reference(value) && !(source == 0 && text.starts_with('#')) {
                references.push(text.into());
            }
        }
        references
    }

    // ---- following them

    fn run(&mut self) {
        loop {
            while let Some(job) = self.queue.pop_front() {
                self.follow(job, true);
            }
            // The other files are all there now: what is still missing has to be fetched.
            let Some(job) = self.later.pop_front() else {
                return;
            };
            self.follow(job, false);
        }
    }

    fn follow(&mut self, job: Job, defer: bool) {
        let text = match self.resolve(job.source, &job.base, &job.reference, defer, 0) {
            Outcome::Later => {
                self.later.push_back(job);
                return;
            }
            Outcome::Found(place) => {
                let text = self.text(place.source, &place.pointer);
                if place.source != 0 && job.kind == Kind::Schema {
                    self.schemas.insert(text.clone());
                }
                let source = Rc::clone(&self.sources[place.source]);
                let value = source.value.pointer(&place.pointer).expect("just found");
                let mut at = place.pointer;
                self.walk(place.source, value, job.kind, &place.base, &mut at);
                text
            }
            Outcome::Failed(text, failure) => {
                // Those inside of the main document are not about other ones.
                if job.source == 0 && text == job.reference && text.starts_with("#/") {
                    return;
                }
                let place = self.text(job.source, &job.place);
                let entry = self.unresolved.entry((text.clone(), failure.clone()));
                let index = entry.index();
                entry.or_insert(Unresolved {
                    text,
                    place,
                    external: failure.external,
                    reason: failure.reason,
                });
                format!("#?{index}")
            }
        };
        if !job.mapping && (job.source != 0 || text != job.reference) {
            self.links.push((job.source, job.place, text));
        }
    }

    /// A place as a reference.
    fn text(&self, source: usize, pointer: &str) -> String {
        let label = &self.sources[source].label;
        if source != 0 && pointer.is_empty() {
            return label.clone();
        }
        // References are percent-decoded.
        format!("{label}#{}", pointer.replace('%', "%25"))
    }

    fn resolve(
        &mut self,
        source: usize,
        base: &str,
        reference: &str,
        defer: bool,
        hops: usize,
    ) -> Outcome {
        let (address, fragment) = reference.split_once('#').unwrap_or((reference, ""));
        let (found, place) = if source == 0 && address.is_empty() {
            // `json_schema::prepare` was here before.
            (0, String::new())
        } else {
            match self.locate(source, base, address, defer) {
                Ok(found) => found,
                Err(Absent::Later) => return Outcome::Later,
                Err(Absent::Missing(label)) => {
                    let text = join_fragment(&label, fragment);
                    return Outcome::Failed(text, Failure::new("no such file"));
                }
                Err(Absent::Failed(label, failure)) => {
                    return Outcome::Failed(join_fragment(&label, fragment), failure);
                }
            }
        };
        if fragment.is_empty() || fragment.starts_with('/') {
            return self.descend(found, &format!("{place}{fragment}"), defer, hops);
        }
        // An anchor is one of the schema around it that has an `$id`, or of the document.
        let resource = self.descend(found, &place, defer, hops);
        let Outcome::Found(resource) = resource else {
            return resource;
        };
        let anchor = format!("{}#{}", resource.base, percent_decode(fragment));
        match self.sources[found].ids.places.get(&anchor).cloned() {
            Some(place) => self.descend(found, &place, defer, hops),
            None => {
                let label = &self.sources[found].label;
                let failure = Failure {
                    external: false,
                    reason: None,
                };
                Outcome::Failed(join_fragment(label, fragment), failure)
            }
        }
    }

    /// Follow a pointer, also through references to other documents on the way.
    fn descend(&mut self, source: usize, pointer: &str, defer: bool, hops: usize) -> Outcome {
        let own = Rc::clone(&self.sources[source]);
        let mut value = &own.value;
        let mut base = own.location.clone();
        let mut at = String::new();
        let mut tokens = pointer.split('/').skip(1);
        while let Some(token) = tokens.next() {
            let token = unescape(token);
            if let Value::Object(map) = value {
                base = own.ids.base(map, &base).0;
            }
            let next = match value {
                Value::Object(map) => map.get(token.as_ref()).map(|next| (next, token.clone())),
                Value::Array(items) => {
                    let index = token.parse::<usize>().ok();
                    index.and_then(|i| Some((items.get(i)?, i.to_string().into())))
                }
                _ => None,
            };
            if let Some((next, token)) = next {
                value = next;
                at = child(&at, &token);
                continue;
            }
            if let Some(Value::String(reference)) = value.get("$ref")
                // In the main document it is as without other ones.
                && (source != 0 || !reference.starts_with('#'))
                && hops < MAX_HOPS
            {
                let rest = tokens.fold(child("", &token).replace('%', "%25"), |rest, token| {
                    format!("{rest}/{token}")
                });
                return match self.resolve(source, &base, reference, defer, hops + 1) {
                    Outcome::Found(place) => {
                        let pointer = format!("{}{rest}", place.pointer.replace('%', "%25"));
                        self.descend(place.source, &pointer, defer, hops + 1)
                    }
                    outcome => outcome,
                };
            }
            let failure = Failure {
                external: false,
                reason: None,
            };
            return Outcome::Failed(format!("{}#{pointer}", own.label), failure);
        }
        // The base of the schema itself: what an `$id` in it says is found when it is walked.
        Outcome::Found(Place {
            source,
            pointer: at,
            base: match value {
                Value::Object(map) => own.ids.base(map, &base).0,
                _ => base,
            },
        })
    }

    /// The document (or the schema with an `$id`) for a reference without its fragment.
    fn locate(
        &mut self,
        source: usize,
        base: &str,
        address: &str,
        defer: bool,
    ) -> Result<(usize, String), Absent> {
        let own = Rc::clone(&self.sources[source]);
        let target = if address.is_empty() {
            base.into()
        } else {
            uri::join(base, &uri::without_backslashes(address))
        };
        if let Some(place) = own.ids.places.get(&target) {
            return Ok((source, place.clone()));
        }
        let mut target = uri::resolve(base, address);
        if uri::scheme(&target).is_none() {
            // The `$id` around it is no address.
            if own.location.is_empty() {
                let failure = Failure {
                    external: true,
                    reason: (self.loader.is_some())
                        .then(|| "there is no `base` to find it from".into()),
                };
                return Err(Absent::Failed(address.into(), failure));
            }
            target = uri::resolve(&own.location, address);
        }
        if uri::is_file(&target) {
            // Neither the web nor a text of unknown origin gets to read files.
            let refusal = if !own.is_local() {
                Some("only files may refer to files")
            } else if uri::file_host(&target) != uri::file_host(&own.location) {
                Some("on another computer")
            } else {
                None
            };
            if let Some(refusal) = refusal {
                return Err(Absent::Failed(address.into(), Failure::new(refusal)));
            }
        }
        if let Some(found) = self.places.get(&target) {
            return Ok(found.clone());
        }
        if !uri::is_url(&target) {
            if !uri::is_file(&target) {
                let failure = Failure::new("neither a file nor a URL");
                return Err(Absent::Failed(address.into(), failure));
            }
            let label = self.label(&own, address, &target);
            return self.load(&own, &target, &label).map(|i| (i, String::new()));
        }
        // Where a file says it has a URL, those next to it have one too.
        if own.is_local()
            && let Value::Object(map) = &own.value
            && let address = uri::canonical(&own.ids.base(map, &own.location).0)
            && let Some(neighbour) = uri::relative(&address, &target)
        {
            let file = uri::resolve(&own.location, &neighbour);
            let label = self.label(&own, &neighbour, &file);
            let found = match self.places.get(&file) {
                Some(found) => Ok(found.clone()),
                None => self.load(&own, &file, &label).map(|i| (i, String::new())),
            };
            match found {
                Err(Absent::Missing(_)) => {}
                Err(absent) => return Err(absent),
                Ok(found) => {
                    self.places.insert(target, found.clone());
                    return Ok(found);
                }
            }
        }
        if defer {
            return Err(Absent::Later);
        }
        let label = self.label(&own, address, &target);
        self.load(&own, &target, &label).map(|i| (i, String::new()))
    }

    /// What to call a document: relative to the main one if it is in the same folder or below,
    /// else as the references write it. It never has more of a path than they have.
    fn label(&self, from: &Source, address: &str, target: &str) -> String {
        let folder = uri::folder(&self.sources[0].location);
        let inside = target.strip_prefix(folder);
        if !folder.is_empty()
            && let Some(inside) = inside.filter(|rest| !rest.is_empty())
        {
            return inside.into();
        }
        if uri::is_url(target) {
            return target.into();
        }
        let address = uri::without_backslashes(address);
        if address.starts_with('/') || uri::scheme(&address).is_some() {
            let path = target.strip_prefix("file:").unwrap_or(target);
            let local = path.strip_prefix("//").filter(|p| p.starts_with('/'));
            let drive = path
                .strip_prefix("///")
                .filter(|p| p.get(1..2) == Some(":"));
            return drive.or(local).unwrap_or(path).into();
        }
        uri::normal_path(&format!("{}{address}", uri::folder(&from.label)))
    }

    fn load(&mut self, from: &Source, target: &str, label: &str) -> Result<usize, Absent> {
        let failed = |failure: Option<Failure>| match failure {
            None => Absent::Missing(label.into()),
            Some(failure) => Absent::Failed(label.into(), failure),
        };
        if let Some(failure) = self.failures.get(target) {
            return Err(failed(failure.clone()));
        }
        self.read(from, target, label).map_err(|failure| {
            self.failures.insert(target.into(), failure.clone());
            failed(failure)
        })
    }

    fn read(&mut self, from: &Source, target: &str, label: &str) -> Result<usize, Option<Failure>> {
        let Some(loader) = &mut self.loader else {
            return Err(Some(Failure {
                external: true,
                reason: None,
            }));
        };
        let loaded = loader(target).map_err(|error| match error {
            LoadError::Missing if uri::is_file(target) => None,
            LoadError::Missing => Some(Failure::new("not found")),
            LoadError::Failed(reason) => Some(Failure::new(&reason)),
        })?;
        let location = loaded.location.map(|location| uri::canonical(&location));
        let location = location.unwrap_or_else(|| target.into());
        if uri::is_url(target) != uri::is_url(&location) {
            return Err(Some(Failure::new(
                "it leads from the web to somewhere else",
            )));
        }
        if let Some((known, place)) = self.places.get(&location)
            && place.is_empty()
        {
            let known = *known;
            self.places.insert(target.into(), (known, String::new()));
            return Ok(known);
        }
        let (value, dialect) = parse_value(&loaded.content)
            .and_then(|value| Ok((declared_dialect(&value)?.unwrap_or(from.dialect), value)))
            .map(|(dialect, value)| (value, dialect))
            .map_err(|error| {
                let lines = error.to_string();
                Some(Failure::new(
                    &lines.split_whitespace().collect::<Vec<_>>().join(" "),
                ))
            })?;
        let mut label = String::from(label);
        while self.labels.contains(&label) {
            label.push('~');
        }
        let index = self.add(value, dialect, location, label);
        self.places.insert(target.into(), (index, String::new()));
        Ok(index)
    }

    // ---- the result

    fn finish(self, root: &mut Value) -> Links {
        let siblings = self.sources[0].dialect.siblings;
        let mut sources: Vec<Source> = self
            .sources
            .into_iter()
            .map(|source| Rc::into_inner(source).expect("nothing else uses it any more"))
            .collect();
        for (source, place, text) in self.links {
            let source = &mut sources[source];
            let object = source.value.pointer_mut(&place);
            let object = object.and_then(Value::as_object_mut);
            let object = object.expect("the reference was there");
            object.insert("$ref".into(), text.into());
            if source.dialect.siblings != siblings && object.len() > 1 {
                object.insert(SIBLINGS.into(), source.dialect.siblings.into());
            }
        }
        let mut sources = sources.into_iter();
        *root = sources.next().expect("the main document").value;
        Links {
            files: sources.map(|source| (source.label, source.value)).collect(),
            schemas: self.schemas.into_iter().collect(),
            unresolved: self.unresolved.into_values().collect(),
        }
    }
}

fn join_fragment(label: &str, fragment: &str) -> String {
    if fragment.is_empty() {
        label.into()
    } else {
        format!("{label}#{fragment}")
    }
}
