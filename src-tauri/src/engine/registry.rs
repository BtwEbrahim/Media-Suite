// src-tauri/src/engine/registry.rs
// Keeps a simple lookup table of registered CLI tool modules.

use crate::engine::types::Module;
use std::collections::HashMap;

/// Stores modules by their unique string id so the runner can look them up.
#[derive(Default)]
pub struct Registry {
    modules: HashMap<&'static str, Box<dyn Module>>,
}

impl Registry {
    /// Creates an empty module registry.
    pub fn new() -> Self {
        Self {
            modules: HashMap::new(),
        }
    }

    /// Registers a module under its `id()`. Panics if that id is already taken.
    pub fn register(&mut self, module: Box<dyn Module>) {
        let id = module.id();
        if self.modules.contains_key(id) {
            panic!("duplicate module id registered: {id}");
        }
        self.modules.insert(id, module);
    }

    /// Looks up a module by id.
    pub fn get(&self, id: &str) -> Option<&dyn Module> {
        self.modules.get(id).map(Box::as_ref)
    }

    /// Returns all registered module ids.
    pub fn ids(&self) -> Vec<&'static str> {
        self.modules.keys().copied().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::types::{JobError, ParseState, Plan, Progress, Resource, Stream};
    use serde_json::{json, Value};

    struct DummyModule(&'static str);

    impl Module for DummyModule {
        fn id(&self) -> &'static str {
            self.0
        }

        fn resource(&self) -> Resource {
            Resource::Cpu
        }

        fn plan(&self, _input: &Value) -> Result<Plan, JobError> {
            Ok(Plan {
                program: "echo".into(),
                args: vec![],
                outputs: vec![],
                total_hint: None,
                created_dirs: Vec::new(),
            })
        }

        fn parse_line(&self, _stream: Stream, _line: &str, _state: &mut ParseState) -> Option<Progress> {
            None
        }

        fn finish(&self, _exit_code: i32, _state: &ParseState) -> Result<Value, JobError> {
            Ok(json!({}))
        }
    }

    // Registers a module and verifies lookup and id listing.
    #[test]
    fn register_and_get_module() {
        let mut reg = Registry::new();
        reg.register(Box::new(DummyModule("pandoc")));

        assert!(reg.get("pandoc").is_some());
        assert!(reg.get("missing").is_none());
        assert_eq!(reg.ids(), vec!["pandoc"]);
    }

    // Duplicate ids should fail fast at startup rather than silently shadowing.
    #[test]
    #[should_panic(expected = "duplicate module id registered: pandoc")]
    fn duplicate_id_panics() {
        let mut reg = Registry::new();
        reg.register(Box::new(DummyModule("pandoc")));
        reg.register(Box::new(DummyModule("pandoc")));
    }
}
