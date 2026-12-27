//! Writing the module.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use indexmap::IndexSet;

use serde_json::Value;

use crate::extras;
use crate::finalize::{Fit, fit};
use crate::ir::{
    Atom, Body, Class, Constraint, Def, DefId, Default, EnumClass, Extra, Field, Module, Ty,
};
use crate::layout::{Expr, Writer};
use crate::lower::split_path;
use crate::names::to_camel;
use crate::validators::{CheckId, Renamed, Used};
use crate::{Options, OutputFormat, python};

pub mod plain;

/// The module, and that with the types that need no class if they have one of their own.
///
/// `second_names` are assigned (`A = B`), other aliases are `type` statements.
pub fn emit(
    module: &Module,
    order: &[DefId],
    second_names: &HashMap<DefId, DefId>,
    options: &Options,
) -> (String, Option<String>) {
    let light = if options.types_module.is_some() {
        without_classes(module)
    } else {
        vec![false; module.defs.len()]
    };
    let (types, models): (Vec<_>, Vec<_>) = order.iter().partition(|id| light[id.0]);
    let part = |part: &[DefId], elsewhere: &[bool]| {
        emit_part(module, part, order, second_names, options, elsewhere)
    };
    let types =
        (options.types_module.is_some()).then(|| part(&types, &vec![false; module.defs.len()]));
    (part(&models, &light), types)
}

/// Which definitions are aliases that don't lead to a class.
fn without_classes(module: &Module) -> Vec<bool> {
    let mut light: Vec<bool> = module.defs.iter().map(|d| d.class().is_none()).collect();
    loop {
        let mut changed = false;
        for (i, def) in module.defs.iter().enumerate() {
            let Body::Alias(ty) = &def.body else { continue };
            let mut heavy = false;
            ty.walk(&mut |ty| heavy |= matches!(ty, Ty::Named(id) if !light[id.0]));
            if light[i] && heavy {
                light[i] = false;
                changed = true;
            }
        }
        if !changed {
            return light;
        }
    }
}

/// One of the modules; `all` are the definitions in both, and `elsewhere` those it imports from
/// `types_module`.
fn emit_part(
    module: &Module,
    order: &[DefId],
    all: &[DefId],
    second_names: &HashMap<DefId, DefId>,
    options: &Options,
    elsewhere: &[bool],
) -> String {
    let mut emitter = Emitter {
        module,
        options,
        all,
        elsewhere,
        base: "BaseModel",
        imports: BTreeMap::new(),
        modules: BTreeSet::new(),
        packages: BTreeSet::new(),
        out: Writer::new(options.line_length),
        tests: Used::default(),
        checks: IndexSet::new(),
        renamed: renamed(module, all),
    };
    let classes = order.iter().any(|id| module.def(*id).class().is_some());
    if let Some(path) = &options.base_class
        && (classes || options.types_module.is_none())
    {
        let (package, name) = split_path(path).expect("checked by lower");
        emitter.imports.entry(package).or_default().insert(name);
        emitter.base = name;
    }
    let mut previous_alias = false;
    for id in order {
        let def = module.def(*id);
        let alias = matches!(def.body, Body::Alias(_));
        emitter.out.out.push_str(if alias && previous_alias {
            "\n"
        } else {
            "\n\n"
        });
        match &def.body {
            Body::Class(class) => match options.output_format {
                OutputFormat::Pydantic => emitter.class(*id, def, class),
                OutputFormat::TypedDict => emitter.typed_dict(def, class),
                OutputFormat::Dataclass => emitter.dataclass(def, class),
                OutputFormat::Msgspec => emitter.structure(def, class),
            },
            Body::Enum(class) => emitter.enum_class(def, class),
            Body::Alias(ty) => match second_names.get(id) {
                Some(first) => emitter.alias("", def, &Ty::Named(*first)),
                None => emitter.alias("type ", def, ty),
            },
        }
        previous_alias = alias;
    }
    emitter.finish()
}

/// Whether a module is from the standard library, as far as types for models are from there.
fn is_standard(module: &str) -> bool {
    matches!(
        module.split('.').next(),
        Some(
            "builtins"
                | "collections"
                | "dataclasses"
                | "datetime"
                | "decimal"
                | "enum"
                | "fractions"
                | "ipaddress"
                | "pathlib"
                | "typing"
                | "uuid"
                | "zoneinfo"
        )
    )
}

struct Emitter<'a> {
    module: &'a Module,
    options: &'a Options,
    /// The definitions that are written, here or in the other module.
    all: &'a [DefId],
    elsewhere: &'a [bool],
    base: &'a str,
    /// Imported names by module.
    imports: BTreeMap<&'a str, BTreeSet<&'a str>>,
    /// Modules imported as a whole.
    modules: BTreeSet<&'static str>,
    /// The same for those that aren't from the standard library.
    packages: BTreeSet<&'static str>,
    out: Writer,
    /// What the checks need, and which ones there are.
    tests: Used,
    checks: IndexSet<CheckId>,
    renamed: Renamed,
}

/// The names of fields that differ from their property, if there are checks.
fn renamed(module: &Module, all: &[DefId]) -> Renamed {
    let mut renamed = Renamed::new();
    if module.checks.is_empty() {
        return renamed;
    }
    let classes = all.iter().filter_map(|id| module.def(*id).class());
    for field in classes.flat_map(|class| &class.fields) {
        if field.name != field.wire {
            let names = renamed.entry(field.wire.clone()).or_default();
            names.insert(field.name.clone());
        }
    }
    renamed
}

/// Add something to a type, in its own `Annotated` if it has one.
fn annotate(ty: Expr, metadata: Expr) -> Expr {
    match ty {
        Expr::Group {
            open,
            close,
            mut items,
            single_comma,
        } if open == "Annotated[" => {
            items.push(metadata);
            Expr::Group {
                open,
                close,
                items,
                single_comma,
            }
        }
        ty => Expr::subscript("Annotated", vec![ty, metadata]),
    }
}

impl<'a> Emitter<'a> {
    fn import(&mut self, module: &'a str, name: &'a str) {
        self.imports.entry(module).or_default().insert(name);
    }

    /// The functions that the checks need.
    fn functions(&mut self) -> String {
        let functions = self.module.checks.functions(&self.checks);
        let mut out = Writer::new(self.options.line_length);
        let mut later: HashSet<usize> = functions.iter().copied().collect();
        for index in functions {
            let function = self.module.checks.function(index);
            let test = self.tests.test(&self.module.checks, &function.test, &later);
            out.assignment(0, "", &Expr::atom(&function.name), Some(&test));
            later.remove(&index);
        }
        let (mut code, imports) = self.tests.code();
        for (module, name) in imports {
            if name.is_empty() {
                self.modules.insert(module);
            } else {
                self.import(module, name);
            }
        }
        if !out.out.is_empty() {
            code.push_str("\n\n");
            code.push_str(&out.out);
        }
        code
    }

    fn finish(mut self) -> String {
        let functions = if self.checks.is_empty() {
            String::new()
        } else {
            self.functions()
        };
        let mut head = Writer::new(self.options.line_length);
        let source = self.options.source_name.as_deref().unwrap_or_default();
        let source: String = source.chars().filter(|c| !c.is_control()).collect();
        // Python reads `coding:` in the first line as the encoding of the file (PEP 263).
        let source = source.replace("coding:", "coding :");
        let source = source.replace("coding=", "coding =");
        let source = if source.is_empty() {
            source
        } else {
            format!(" from {source}")
        };
        head.line(0, &format!("# Generated by oxmodel{source}. Do not edit."));
        head.out.push_str("\nfrom __future__ import annotations\n");
        let (standard, other): (Vec<_>, Vec<_>) = self
            .imports
            .iter()
            .partition(|(module, _)| is_standard(module));
        if !self.modules.is_empty() || !standard.is_empty() {
            head.out.push('\n');
        }
        for module in &self.modules {
            head.line(0, &format!("import {module}"));
        }
        for (i, group) in [standard, other].iter().enumerate() {
            if i == 1 && !(group.is_empty() && self.packages.is_empty()) {
                head.out.push('\n');
                for package in &self.packages {
                    head.line(0, &format!("import {package}"));
                }
            }
            for (module, names) in group {
                let mut names: Vec<&str> = names.iter().copied().collect();
                // The order of isort: constants first, capitals count as small letters.
                names.sort_by_key(|name| {
                    let constant = name.len() > 1 && !name.contains(char::is_lowercase);
                    // The only function among them
                    let function = **name == *"model_validator";
                    (!constant, function, name.to_lowercase())
                });
                let line = format!("from {module} import {}", names.join(", "));
                if line.chars().count() <= self.options.line_length {
                    head.line(0, &line);
                } else {
                    head.line(0, &format!("from {module} import ("));
                    names
                        .iter()
                        .for_each(|name| head.line(4, &format!("{name},")));
                    head.line(0, ")");
                }
            }
        }
        head.out + &functions + &self.out.out
    }

    fn alias(&mut self, statement: &str, def: &Def, ty: &Ty) {
        let extras = def.extras.of_alias();
        let ty = if extras.is_empty() {
            self.ty(ty)
        } else if matches!(ty, Ty::Checked(..)) {
            self.import("pydantic", "Field");
            annotate(self.ty(ty), Expr::call("Field", extras))
        } else {
            self.annotated(ty, extras)
        };
        self.out
            .assignment(0, &format!("{statement}{} = ", def.name), &ty, None);
        if let Some(description) = &def.description {
            self.out.line(0, &python::docstring(description, 0));
        }
    }

    fn header(&mut self, name: &str, base: &str) {
        let header = format!("class {name}({base}):");
        if header.chars().count() <= self.options.line_length {
            self.out.line(0, &header);
        } else {
            self.out.line(0, &format!("class {name}("));
            self.out.line(4, base);
            self.out.line(0, "):");
        }
    }

    fn class(&mut self, id: DefId, def: &Def, class: &Class) {
        let base = match class.base {
            Some(base) => &self.module.def(base).name,
            None => {
                if self.options.base_class.is_none() {
                    self.import("pydantic", "BaseModel");
                }
                self.base
            }
        };
        self.header(&def.name, base);
        if let Some(description) = &def.description {
            self.out.line(4, &python::docstring(description, 4));
        }
        let mut config = self.config(class);
        config.extend(extras::of_class(self.module, id));
        let empty = config.is_empty() && class.fields.is_empty() && class.checks.is_empty();
        if def.description.is_some() && !empty {
            self.out.out.push('\n');
        }
        if !config.is_empty() {
            self.import("pydantic", "ConfigDict");
            let config = Expr::call("ConfigDict", config);
            self.out.assignment(4, "model_config = ", &config, None);
            if !class.fields.is_empty()
                || !class.checks.is_empty()
                || matches!(class.extra, Extra::Typed(_))
            {
                self.out.out.push('\n');
            }
        }
        if let Extra::Typed(ty) = &class.extra {
            let annotation = Expr::subscript("dict", vec![Expr::atom("str"), self.ty(ty)]);
            self.import("pydantic", "Field");
            let init = Expr::call("Field", vec![Expr::atom("init=False")]);
            self.out
                .assignment(4, "__pydantic_extra__: ", &annotation, Some(&init));
        }
        for field in &class.fields {
            self.field(field);
        }
        if !class.checks.is_empty() {
            self.checks.extend(&class.checks);
            let constants = self.constants(def);
            let checks = &self.module.checks;
            let check = self
                .tests
                .check_model(checks, &class.checks, &self.renamed, &constants);
            if !class.fields.is_empty() || matches!(class.extra, Extra::Typed(_)) {
                self.out.out.push('\n');
            }
            // Each class has a name of its own: the check of a base is not replaced.
            let name = Expr::atom(format!("_check_{}", def.name));
            self.out.assignment(4, "", &name, Some(&check));
        }
        if empty && def.description.is_none() {
            self.out.line(4, "pass");
        }
    }

    /// The constants with a default in a class, its bases and its subclasses.
    fn constants(&self, def: &Def) -> BTreeSet<&'a str> {
        let mut constants = BTreeSet::new();
        for id in self.all {
            let family = || self.module.lineage(*id);
            let own = def.class().expect("called for classes");
            if self.options.constant_defaults && family().any(|class| std::ptr::eq(class, own)) {
                let names = family().flat_map(|class| &class.constants);
                constants.extend(names.map(String::as_str));
            }
        }
        constants
    }

    fn enum_class(&mut self, def: &Def, class: &EnumClass) {
        let base = class.base();
        self.import("enum", base);
        self.header(&def.name, base);
        if let Some(description) = &def.description {
            self.out.line(4, &python::docstring(description, 4));
            self.out.out.push('\n');
        }
        for (name, value) in class.names.iter().zip(&class.values) {
            let value = python::value(value);
            self.out.assignment(4, &format!("{name} = "), &value, None);
        }
    }

    fn config(&self, class: &Class) -> Vec<Expr> {
        let mut config = Vec::new();
        match class.extra {
            Extra::Unspecified if class.kept.is_some() => config.push("extra=\"allow\""),
            Extra::Unspecified => {}
            Extra::Allow | Extra::Typed(_) => config.push("extra=\"allow\""),
            Extra::Forbid => config.push("extra=\"forbid\""),
        }
        let own_config = self.options.alias_config && !self.options.camel_aliases;
        let aliased =
            |class: &Class| own_config && class.fields.iter().any(|field| field.name != field.wire);
        let bases = || {
            class
                .base
                .into_iter()
                .flat_map(|base| self.module.lineage(base))
        };
        let open = std::iter::once(class)
            .chain(bases())
            .find(|class| class.extra != Extra::Unspecified)
            .is_some_and(|class| matches!(class.extra, Extra::Allow | Extra::Typed(_)));
        // Where any property is allowed, one with the name of a field is still another one.
        let open = open
            || std::iter::once(class)
                .chain(bases())
                .flat_map(|class| &class.fields)
                .any(|f| f.name != f.wire && class.only_aliases.contains(&f.wire));
        if aliased(class) && !open {
            config.push("validate_by_name=True");
        } else if open && bases().any(aliased) {
            config.push("validate_by_name=False");
        }
        if aliased(class) {
            config.push("serialize_by_alias=True");
        }
        let guarded = |field: &Field| {
            ["model_validate", "model_dump"]
                .iter()
                .any(|prefix| field.name.starts_with(prefix))
        };
        if class.fields.iter().any(guarded) {
            config.push("protected_namespaces=()");
        }
        config.into_iter().map(Expr::atom).collect()
    }

    fn field(&mut self, field: &Field) {
        let mut args = Vec::new();
        let mut validate = false;
        let default = match &field.default {
            Default::Required => None,
            Default::Missing => Some(Expr::atom("None")),
            Default::Value(value) => Some(self.default(&field.ty, value)),
            Default::Validated(value) => {
                validate = true;
                Some(python::value(value))
            }
        };
        let implied = if self.options.camel_aliases {
            to_camel(&field.name)
        } else {
            Some(field.name.clone())
        };
        if implied.as_ref() != Some(&field.wire) {
            args.push(Expr::atom(format!("alias={}", python::string(&field.wire))));
        }
        if validate {
            args.push(Expr::atom("validate_default=True"));
        }
        if field.deprecated {
            args.push(Expr::atom("deprecated=True"));
        }
        args.extend(field.extras.title());
        if let Some(description) = &field.description {
            args.push(Expr::atom(format!(
                "description={}",
                python::string(description)
            )));
        }
        args.extend(field.extras.after_description());
        let value = if args.is_empty() {
            default
        } else {
            self.import("pydantic", "Field");
            if let Some(default) = default {
                args.insert(0, Expr::prefixed("default=", default));
            }
            Some(Expr::call("Field", args))
        };
        let ty = match &field.default {
            Default::Missing => self.ty(&field.ty.clone().nullable()),
            _ => self.ty(&field.ty),
        };
        self.out
            .assignment(4, &format!("{}: ", field.name), &ty, value.as_ref());
    }

    /// A default of the type it is for: with the members of enum classes, not their values.
    fn default(&mut self, ty: &Ty, value: &Value) -> Expr {
        let module = self.module;
        match (ty, value) {
            _ if !self.options.enum_classes => python::value(value),
            (Ty::Named(id) | Ty::Members(id), _) => match &module.def(*id).body {
                Body::Alias(ty) => self.default(ty, value),
                Body::Class(_) => python::value(value),
                Body::Enum(class) => {
                    let name = self.name(*id);
                    let member = class.member(value).expect("checked by finalize");
                    Expr::atom(format!("{name}.{member}"))
                }
            },
            (Ty::Nullable(inner) | Ty::Constrained(inner, _) | Ty::Checked(inner, _), _)
                if !value.is_null() =>
            {
                self.default(inner, value)
            }
            (Ty::List(inner), Value::Array(items)) => {
                Expr::list(items.iter().map(|item| self.default(inner, item)).collect())
            }
            (Ty::Dict(inner), Value::Object(map)) => {
                let items = map.iter().map(|(key, item)| {
                    let key = format!("{}: ", python::string(key));
                    Expr::prefixed(key, self.default(inner, item))
                });
                Expr::dict(items.collect())
            }
            (Ty::Union(union), _) => {
                let mut members = union.members.iter();
                let member = members.find(|ty| fit(module, ty, value) == Fit::Plain);
                member.map_or_else(|| python::value(value), |ty| self.default(ty, value))
            }
            _ => python::value(value),
        }
    }

    /// The name of a definition, imported if it is in the other module.
    fn name(&mut self, id: DefId) -> &'a str {
        let name = &*self.module.def(id).name;
        if self.elsewhere[id.0]
            && let Some(module) = &self.options.types_module
        {
            self.import(module, name);
        }
        name
    }

    fn ty(&mut self, ty: &Ty) -> Expr {
        match ty {
            Ty::Atom(atom) => self.atom(*atom),
            Ty::Literal(values) => {
                self.import("typing", "Literal");
                Expr::subscript("Literal", values.iter().map(python::value).collect())
            }
            Ty::List(inner) => Expr::subscript("list", vec![self.ty(inner)]),
            Ty::Dict(inner) => Expr::subscript("dict", vec![Expr::atom("str"), self.ty(inner)]),
            Ty::Tuple(items) => {
                Expr::subscript("tuple", items.iter().map(|item| self.ty(item)).collect())
            }
            Ty::Named(id) => Expr::atom(self.name(*id)),
            Ty::Own(index, _) => {
                let path = &self.module.own_types[*index];
                let (module, name) = split_path(path).expect("checked by lower");
                self.import(module, name);
                Expr::atom(name)
            }
            Ty::Members(id) => {
                self.import("typing", "Literal");
                let name = self.name(*id);
                let Body::Enum(class) = &self.module.def(*id).body else {
                    unreachable!("only enum classes have members")
                };
                let members = class.names.iter();
                let members = members.map(|member| Expr::atom(format!("{name}.{member}")));
                Expr::subscript("Literal", members.collect())
            }
            Ty::Constrained(inner, constraints) => {
                let args = constraints.iter().map(|constraint| match constraint {
                    Constraint::Number(name, number) => Expr::atom(format!("{name}={number}")),
                    Constraint::Length(name, length) => Expr::atom(format!("{name}={length}")),
                    Constraint::Pattern(pattern) => {
                        Expr::atom(format!("pattern={}", python::string(pattern)))
                    }
                    Constraint::PythonPattern(pattern)
                        if self.options.output_format == OutputFormat::Msgspec =>
                    {
                        Expr::atom(format!("pattern={}", python::string(pattern)))
                    }
                    Constraint::PythonPattern(pattern) => {
                        let pattern = Expr::atom(python::string(pattern));
                        Expr::prefixed("pattern=", Expr::call("re.compile", vec![pattern]))
                    }
                });
                let args = args.collect();
                if self.options.output_format == OutputFormat::Pydantic
                    && constraints
                        .iter()
                        .any(|c| matches!(c, Constraint::PythonPattern(_)))
                {
                    self.modules.insert("re");
                }
                if **inner == Ty::Atom(Atom::NumberDecimal) {
                    self.import("typing", "Annotated");
                    self.import("decimal", "Decimal");
                    self.import("pydantic", "Field");
                    let serializer = self.number_decimal_serializer();
                    return Expr::subscript(
                        "Annotated",
                        vec![Expr::atom("Decimal"), Expr::call("Field", args), serializer],
                    );
                }
                self.annotated(inner, args)
            }
            Ty::Checked(inner, checks) => {
                self.import("typing", "Annotated");
                let inner = self.ty(inner);
                self.checks.extend(checks);
                let check = self.tests.check(&self.module.checks, checks, &self.renamed);
                annotate(inner, check)
            }
            Ty::Nullable(inner) => {
                let mut members = match self.ty(inner) {
                    Expr::Union(members) => members,
                    other => vec![other],
                };
                members.push(Expr::atom("None"));
                Expr::Union(members)
            }
            Ty::Union(union) => {
                let members = union.members.iter().map(|member| self.ty(member)).collect();
                let members = Expr::Union(members);
                match &union.discriminator {
                    Some(name) if self.options.output_format == OutputFormat::Pydantic => {
                        self.import("typing", "Annotated");
                        self.import("pydantic", "Field");
                        let tag = Expr::atom(format!("discriminator={}", python::string(name)));
                        let args = vec![members, Expr::call("Field", vec![tag])];
                        Expr::subscript("Annotated", args)
                    }
                    _ => members,
                }
            }
        }
    }

    fn annotated(&mut self, inner: &Ty, args: Vec<Expr>) -> Expr {
        self.import("typing", "Annotated");
        let function = if self.options.output_format == OutputFormat::Msgspec {
            self.packages.insert("msgspec");
            "msgspec.Meta"
        } else {
            self.import("pydantic", "Field");
            "Field"
        };
        let inner = self.ty(inner);
        Expr::subscript("Annotated", vec![inner, Expr::call(function, args)])
    }

    fn number_decimal_serializer(&mut self) -> Expr {
        self.import("pydantic", "PlainSerializer");
        Expr::call(
            "PlainSerializer",
            vec![Expr::atom("float"), Expr::atom("when_used=\"json\"")],
        )
    }

    fn atom(&mut self, atom: Atom) -> Expr {
        let name = atom.python();
        let format = self.options.output_format;
        if format != OutputFormat::Pydantic {
            match atom {
                Atom::DateTime => {
                    self.modules.insert("datetime as dt");
                    if format == OutputFormat::Msgspec {
                        self.import("typing", "Annotated");
                        self.packages.insert("msgspec");
                    }
                    return plain::date_time(format);
                }
                Atom::NumberDecimal => {
                    self.import("decimal", name);
                    return Expr::atom(name);
                }
                _ => {}
            }
        }
        match atom {
            Atom::Any => self.import("typing", name),
            Atom::Decimal => self.import("decimal", name),
            Atom::NumberDecimal => {
                self.import("typing", "Annotated");
                self.import("decimal", name);
                let serializer = self.number_decimal_serializer();
                return Expr::subscript("Annotated", vec![Expr::atom(name), serializer]);
            }
            Atom::Uuid => self.import("uuid", name),
            Atom::Ipv4 | Atom::Ipv6 => self.import("ipaddress", name),
            Atom::Url | Atom::DateTime | Atom::Base64 => self.import("pydantic", name),
            Atom::Date | Atom::Time => {
                self.modules.insert("datetime as dt");
            }
            Atom::None | Atom::Bool | Atom::Int | Atom::Float | Atom::Str | Atom::Bytes => {}
        }
        Expr::atom(name)
    }
}
