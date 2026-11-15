use std::collections::BTreeMap;

use crate::loader::Job;

/// File defaults, then `--param` overrides (last one wins). Lists every required param left unset.
pub fn merge_params(
    job: &Job,
    overrides: &[(String, String)],
) -> Result<BTreeMap<String, String>, Vec<String>> {
    let mut errors: Vec<String> = overrides
        .iter()
        .filter(|(name, _)| !job.params.contains_key(name))
        .map(|(name, _)| format!("unknown param `{name}`"))
        .collect();
    let mut params = BTreeMap::new();
    for (name, default) in &job.params {
        let set = overrides.iter().rev().find(|(n, _)| n == name);
        match set.map(|(_, v)| v.clone()).or_else(|| default.clone()) {
            Some(value) => {
                params.insert(name.clone(), value);
            }
            None => errors.push(format!("missing required param `{name}`")),
        }
    }
    if errors.is_empty() {
        Ok(params)
    } else {
        Err(errors)
    }
}
