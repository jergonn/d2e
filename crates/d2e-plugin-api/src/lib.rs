//! Compiled-in plugin boundary for 3D2Everything.
//!
//! Phase 0 supports static, in-process plugins only. A [`Plugin`] contributes
//! descriptors (metadata) to a [`PluginRegistry`]; the registry validates and
//! stores them but never executes anything. There is no dynamic loading and no
//! sandbox in this crate.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::fmt;

pub use d2e_core::PluginManifest;

/// The kind of a plugin contribution. Kinds are display-level categories in
/// Phase 0; they do not grant any capability by themselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ContributionKind {
    /// An example template descriptor. Registering one never creates geometry.
    Template,
}

/// A descriptor contributed by a plugin. Descriptions are placeholders only;
/// nothing here is executable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Contribution {
    pub id: String,
    pub kind: ContributionKind,
    pub name: String,
    pub description: String,
}

/// A static, compiled-in plugin.
///
/// Implementations must be cheap and side-effect free: both methods may be
/// called during bootstrap, and `contributions` is called once on registration.
pub trait Plugin: Send + Sync {
    /// Identity and human-readable metadata for the plugin.
    fn manifest(&self) -> PluginManifest;

    /// Descriptors this plugin contributes. Returned values are owned so the
    /// registry never holds a borrow of the plugin.
    fn contributions(&self) -> Vec<Contribution>;
}

/// A plugin as stored in the registry: its manifest plus its contributions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisteredPlugin {
    pub manifest: PluginManifest,
    pub contributions: Vec<Contribution>,
}

/// Reasons a plugin can be rejected at bootstrap. Invalid registrations never
/// modify the registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryError {
    /// A manifest or contribution text field was empty or whitespace-only.
    EmptyField { plugin: String, field: &'static str },
    /// Another plugin with the same manifest id is already registered.
    DuplicatePlugin(String),
    /// The same plugin returned two contributions with the same id.
    DuplicateContribution {
        plugin_id: String,
        contribution_id: String,
    },
}

impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyField { plugin, field } => {
                write!(f, "plugin `{plugin}` has an empty `{field}`")
            }
            Self::DuplicatePlugin(id) => write!(f, "plugin id `{id}` is already registered"),
            Self::DuplicateContribution {
                plugin_id,
                contribution_id,
            } => write!(
                f,
                "plugin `{plugin_id}` returned contribution id `{contribution_id}` more than once"
            ),
        }
    }
}

impl std::error::Error for RegistryError {}

/// Registry of compiled-in plugins. Registration happens once during host
/// bootstrap; afterwards the registry is only read for snapshots.
#[derive(Debug, Default)]
pub struct PluginRegistry {
    plugins: Vec<RegisteredPlugin>,
}

impl PluginRegistry {
    /// Create an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Validate a plugin and add its manifest and contributions.
    ///
    /// Rejected registrations leave the registry unchanged. Contribution ids
    /// must be unique within one plugin; different plugins may reuse an id.
    /// On success the stored entry is returned for convenient inspection.
    pub fn register<P: Plugin + ?Sized>(
        &mut self,
        plugin: &P,
    ) -> Result<&RegisteredPlugin, RegistryError> {
        let manifest = plugin.manifest();
        validate_manifest(&manifest)?;
        if self
            .plugins
            .iter()
            .any(|existing| existing.manifest.id == manifest.id)
        {
            return Err(RegistryError::DuplicatePlugin(manifest.id));
        }

        let contributions = plugin.contributions();
        for contribution in &contributions {
            for (field, value) in [
                ("contribution.id", contribution.id.as_str()),
                ("contribution.name", contribution.name.as_str()),
                (
                    "contribution.description",
                    contribution.description.as_str(),
                ),
            ] {
                if value.trim().is_empty() {
                    return Err(RegistryError::EmptyField {
                        plugin: manifest.id.clone(),
                        field,
                    });
                }
            }
        }
        for (index, contribution) in contributions.iter().enumerate() {
            if contributions[..index]
                .iter()
                .any(|earlier| earlier.id == contribution.id)
            {
                return Err(RegistryError::DuplicateContribution {
                    plugin_id: manifest.id.clone(),
                    contribution_id: contribution.id.clone(),
                });
            }
        }

        let index = self.plugins.len();
        self.plugins.push(RegisteredPlugin {
            manifest,
            contributions,
        });
        Ok(&self.plugins[index])
    }

    /// Registered plugins in registration order.
    pub fn plugins(&self) -> &[RegisteredPlugin] {
        &self.plugins
    }

    /// Number of registered plugins.
    pub fn len(&self) -> usize {
        self.plugins.len()
    }

    /// Whether no plugin has been registered yet.
    pub fn is_empty(&self) -> bool {
        self.plugins.is_empty()
    }
}

fn validate_manifest(manifest: &PluginManifest) -> Result<(), RegistryError> {
    for (field, value) in [
        ("manifest.id", manifest.id.as_str()),
        ("manifest.name", manifest.name.as_str()),
        ("manifest.version", manifest.version.as_str()),
        ("manifest.description", manifest.description.as_str()),
    ] {
        if value.trim().is_empty() {
            return Err(RegistryError::EmptyField {
                plugin: manifest.id.clone(),
                field,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct StubPlugin {
        manifest: PluginManifest,
        contributions: Vec<Contribution>,
    }

    impl Plugin for StubPlugin {
        fn manifest(&self) -> PluginManifest {
            self.manifest.clone()
        }

        fn contributions(&self) -> Vec<Contribution> {
            self.contributions.clone()
        }
    }

    fn manifest(id: &str) -> PluginManifest {
        PluginManifest {
            id: id.to_owned(),
            name: "Stub Plugin".to_owned(),
            version: "0.1.0".to_owned(),
            description: "A test plugin.".to_owned(),
        }
    }

    fn contribution(id: &str, kind: ContributionKind) -> Contribution {
        Contribution {
            id: id.to_owned(),
            kind,
            name: "Stub Contribution".to_owned(),
            description: "A test contribution.".to_owned(),
        }
    }

    fn stub(id: &str, contributions: Vec<Contribution>) -> StubPlugin {
        StubPlugin {
            manifest: manifest(id),
            contributions,
        }
    }

    #[test]
    fn registers_a_plugin_and_exposes_its_contributions() {
        let mut registry = PluginRegistry::new();
        assert!(registry.is_empty());

        let plugin = stub(
            "acme.demo",
            vec![
                contribution("template.box", ContributionKind::Template),
                contribution("template.cylinder", ContributionKind::Template),
            ],
        );
        let registered = registry.register(&plugin).expect("valid plugin");
        assert_eq!(registered.manifest.id, "acme.demo");
        assert_eq!(registered.manifest.name, "Stub Plugin");
        assert_eq!(registered.contributions.len(), 2);
        assert_eq!(registered.contributions[0].kind, ContributionKind::Template);
        assert_eq!(registered.contributions[1].kind, ContributionKind::Template);

        assert_eq!(registry.len(), 1);
        assert!(!registry.is_empty());
        assert_eq!(registry.plugins()[0].manifest.name, "Stub Plugin");
    }

    #[test]
    fn duplicate_plugin_registration_is_rejected_without_mutation() {
        let mut registry = PluginRegistry::new();
        registry
            .register(&stub("acme.demo", vec![]))
            .expect("first registration");
        let before = registry.plugins().to_vec();

        let error = registry
            .register(&stub(
                "acme.demo",
                vec![contribution("template.box", ContributionKind::Template)],
            ))
            .unwrap_err();
        assert_eq!(
            error,
            RegistryError::DuplicatePlugin("acme.demo".to_owned())
        );
        assert_eq!(registry.plugins(), before.as_slice());
    }

    #[test]
    fn manifest_and_contribution_fields_are_validated() {
        let mut registry = PluginRegistry::new();

        let mut plugin = stub("acme.bad", vec![]);
        plugin.manifest.name = "   ".to_owned();
        assert_eq!(
            registry.register(&plugin).unwrap_err(),
            RegistryError::EmptyField {
                plugin: "acme.bad".to_owned(),
                field: "manifest.name",
            }
        );

        let mut plugin = stub("acme.bad", vec![]);
        plugin.manifest.version = String::new();
        assert_eq!(
            registry.register(&plugin).unwrap_err(),
            RegistryError::EmptyField {
                plugin: "acme.bad".to_owned(),
                field: "manifest.version",
            }
        );

        let mut plugin = stub("acme.bad", vec![]);
        plugin.manifest.id = " ".to_owned();
        assert_eq!(
            registry.register(&plugin).unwrap_err(),
            RegistryError::EmptyField {
                plugin: " ".to_owned(),
                field: "manifest.id",
            }
        );

        let cases = [
            (
                Contribution {
                    id: "  ".to_owned(),
                    ..contribution("ignored", ContributionKind::Template)
                },
                "contribution.id",
            ),
            (
                Contribution {
                    name: String::new(),
                    ..contribution("template.box", ContributionKind::Template)
                },
                "contribution.name",
            ),
            (
                Contribution {
                    description: "\t".to_owned(),
                    ..contribution("template.box", ContributionKind::Template)
                },
                "contribution.description",
            ),
        ];
        for (bad, field) in cases {
            let plugin = stub("acme.bad", vec![bad]);
            assert_eq!(
                registry.register(&plugin).unwrap_err(),
                RegistryError::EmptyField {
                    plugin: "acme.bad".to_owned(),
                    field,
                }
            );
        }

        let plugin = stub(
            "acme.bad",
            vec![
                contribution("duplicate", ContributionKind::Template),
                contribution("duplicate", ContributionKind::Template),
            ],
        );
        assert_eq!(
            registry.register(&plugin).unwrap_err(),
            RegistryError::DuplicateContribution {
                plugin_id: "acme.bad".to_owned(),
                contribution_id: "duplicate".to_owned(),
            }
        );

        assert!(
            registry.is_empty(),
            "invalid registrations must not mutate the registry"
        );
    }

    #[test]
    fn different_plugins_may_reuse_a_contribution_id() {
        let mut registry = PluginRegistry::new();
        registry
            .register(&stub(
                "acme.one",
                vec![contribution("shared", ContributionKind::Template)],
            ))
            .expect("first plugin is valid");
        registry
            .register(&stub(
                "acme.two",
                vec![contribution("shared", ContributionKind::Template)],
            ))
            .expect("a second plugin may use the same contribution id");
        assert_eq!(registry.len(), 2);
    }

    #[test]
    fn contribution_kinds_serialize_to_the_frontend_contract() {
        let template =
            serde_json::to_value(contribution("template.box", ContributionKind::Template)).unwrap();
        assert_eq!(template["kind"], "template");
    }
}
