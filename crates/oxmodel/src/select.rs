//! Only some schemas, with the options for it. Everything is lowered first and what isn't wanted is
//! left out at the end, so that names don't depend on the selection.

use std::collections::HashSet;

use crate::document::{child, unescape};
use crate::finalize::walk_types;
use crate::ir::{DefId, Module, Ty};
use crate::operations::PATHS;
use crate::{Error, Options};

/// What the options select.
#[derive(Clone, Copy)]
pub struct Selection<'a> {
    keys: &'a [String],
    paths: &'a [String],
}

impl<'a> Selection<'a> {
    /// `None`: everything.
    pub fn new(options: &'a Options) -> Result<Option<Self>, Error> {
        let (keys, paths) = (&*options.only, &*options.only_paths);
        if let Some(path) = paths.first()
            && !options.operations
            && !options.parameters
            && !options.response_headers
        {
            let problem = "selecting paths needs `operations`, `parameters` or `response_headers`";
            return Err(Error::Selection(path.clone(), problem));
        }
        Ok((!keys.is_empty() || !paths.is_empty()).then_some(Self { keys, paths }))
    }

    pub fn keys(&self) -> &'a [String] {
        self.keys
    }

    pub fn paths(&self) -> &'a [String] {
        self.paths
    }

    pub fn has_path(&self, path: &str) -> bool {
        self.paths.iter().any(|pattern| matches(pattern, path))
    }

    /// Whether something in a path is selected: the path, or a schema in it.
    pub fn touches_path(&self, path: &str) -> bool {
        let places = PATHS.map(|key| child(&child("#", key), path) + "/");
        let inside = |key: &String| places.iter().any(|place| key.starts_with(place));
        self.has_path(path) || self.keys.iter().any(inside)
    }

    /// Whether the place of a problem may matter: it does unless it is in another path.
    pub fn touches_place(&self, place: &str) -> bool {
        let mut tokens = place.strip_prefix("#/").unwrap_or_default().split('/');
        let in_paths = tokens.next().is_some_and(|first| PATHS.contains(&first));
        let path = tokens.next().filter(|_| in_paths);
        path.is_none_or(|path| self.touches_path(&unescape(path)))
    }
}

/// Whether a text is like a pattern in which `*` stands for any text.
pub fn matches(pattern: &str, text: &str) -> bool {
    let Some((start, mut rest)) = pattern.split_once('*') else {
        return pattern == text;
    };
    let Some(mut text) = text.strip_prefix(start) else {
        return false;
    };
    // The first place for each part leaves the most for those after it.
    while let Some((part, after)) = rest.split_once('*') {
        let Some(place) = text.find(part) else {
            return false;
        };
        text = &text[place + part.len()..];
        rest = after;
    }
    text.ends_with(rest)
}

/// Some definitions and all that they use.
pub fn reachable(module: &Module, roots: &[DefId]) -> HashSet<DefId> {
    let mut found: HashSet<DefId> = HashSet::new();
    let mut stack = roots.to_vec();
    while let Some(id) = stack.pop() {
        if !found.insert(id) {
            continue;
        }
        stack.extend(module.def(id).class().and_then(|class| class.base));
        walk_types(module, id, |_, ty| {
            if let Ty::Named(id) | Ty::Members(id) = ty {
                stack.push(*id);
            }
        });
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns() {
        for (pattern, text, expected) in [
            ("/pets", "/pets", true),
            ("/pets", "/pets/{id}", false),
            ("/pets*", "/pets/{id}", true),
            ("/pets/*", "/pets", false),
            ("*/{id}", "/pets/{id}", true),
            ("/a*b*c", "/a-b-b-c", true),
            ("/a*b*c", "/a-c-b", false),
            ("/a*a", "/a", false),
            ("*", "", true),
            ("**", "/x", true),
        ] {
            assert_eq!(matches(pattern, text), expected, "{pattern} {text}");
        }
    }
}
