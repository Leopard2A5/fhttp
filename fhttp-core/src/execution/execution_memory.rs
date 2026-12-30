use std::cell::RefCell;
use std::collections::hash_map::{Entry, OccupiedEntry};
use std::collections::HashMap;
use std::env;
use std::env::VarError;
use std::path::PathBuf;
use anyhow::anyhow;
use promptly::prompt;
use serde::de::VariantAccess;
use crate::path_utils::{CanonicalizedPathBuf, RelativePath};
use crate::{Config, Profile};
use crate::profiles::ProfileVariable;

pub struct ExecutionMemory {
    source_path: PathBuf,
    responses: HashMap<CanonicalizedPathBuf, String>,
    variables: RefCell<HashMap<String, ProfileVariable>>,
}

pub struct VariableBorrow<'a> {
    execution_memory: &'a ExecutionMemory,
    variable: OccupiedEntry<'a, String, ProfileVariable>,
}

impl VariableBorrow<'_> {
    pub fn resolve<'d>(
        &self,
        config: &Config,
        for_dependency: bool,
    ) -> anyhow::Result<String> {
        let variable = self.variable.get();

        match variable {
            ProfileVariable::Request { request } => {
                let path = self.execution_memory.source_path.get_dependency_path(request)?;
                Ok(self.execution_memory.responses.get(&path).unwrap().clone())
            }
            v @ ProfileVariable::StringValue(_) |
            v @ ProfileVariable::PassSecret { .. } |
            v @ ProfileVariable::OnePasswordSecret { .. } => v.get(config, for_dependency),
        }
    }
}

impl ExecutionMemory {
    pub fn new(profile: Profile) -> Self {
        ExecutionMemory {
            source_path: profile.source_path,
            responses: HashMap::new(),
            variables: RefCell::new(profile.variables),
        }
    }

    pub fn store_response<V: Into<String>>(
        &mut self,
        path: CanonicalizedPathBuf,
        value: V
    ) {
        self.responses.insert(path, value.into());
    }

    pub fn get_variable<'d>(&mut self, key: &str, default: Option<&'d str>) -> Option<VariableBorrow> {
        let entry = self.variables.borrow().entry(key.to_owned());

        match entry {
            Entry::Occupied(variable) => Some(VariableBorrow { execution_memory: self, variable, }),
            Entry::Vacant(_) => None,
        }
    }

    pub fn get<'a, K: Into<&'a str>>(
        &self,
        key: K,
        config: &Config,
        default: Option<&'a str>,
        for_dependency: bool,
    ) -> anyhow::Result<String> {
        let key = key.into();

        match self.variables.borrow().get(key) {
            Some(ProfileVariable::Request { request }) => {
                let path = self.source_path.get_dependency_path(request)?;
                Ok(self.responses.get(&path).unwrap().clone())
            }
            Some(var) => var.get(config, for_dependency),
            None => self.get_from_environment(key, config, default),
        }
    }

    pub fn get_from_environment(&self, key: &str, config: &Config, default: Option<&str>) -> anyhow::Result<String> {
        match env::var(key) {
            Ok(value) => Ok(value),
            Err(VarError::NotUnicode(_)) => {
                Err(anyhow!("environment variable {} is not unicode!", key))
            }
            Err(VarError::NotPresent) => match default {
                Some(default) => Ok(default.to_owned()),
                None => match config.prompt_missing_env_vars() {
                    true => {
                        let value = prompt::<String, _>(&key).unwrap();
                        self.variables.borrow_mut().insert(key.to_owned(), ProfileVariable::StringValue(value.clone()));
                        Ok(value)
                    }
                    false => Err(anyhow!(format!("missing environment variable {}", key))),
                },
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::env;
    use crate::{Config, Profile};
    use crate::execution::execution_memory::ExecutionMemory;

    #[test]
    fn get_should_default_to_env_vars() -> anyhow::Result<()> {
        unsafe { env::set_var("a", "A"); }

        let exec_mem = ExecutionMemory::new(Profile::empty(env::current_dir()?));

        assert_eq!(
            exec_mem.get("a", &Config::default(), None, true)?,
            String::from("A")
        );

        Ok(())
    }
}