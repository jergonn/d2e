//! First-party demo plugin for 3D2Everything.
//!
//! It exists only to prove the compiled-in plugin boundary: registering it
//! contributes one template descriptor. The descriptor does nothing — this
//! crate creates no geometry or files.

#![forbid(unsafe_code)]

use d2e_plugin_api::{Contribution, ContributionKind, Plugin, PluginManifest};

/// Stateless demo plugin. Register it with
/// `registry.register(&DemoPlugin)`.
#[derive(Debug, Default, Clone, Copy)]
pub struct DemoPlugin;

impl Plugin for DemoPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            id: "d2e.demo".to_owned(),
            name: "示例插件".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            description: "阶段 0 内置示例：演示编译期内置插件与贡献注册，不执行任何建模操作。"
                .to_owned(),
        }
    }

    fn contributions(&self) -> Vec<Contribution> {
        vec![Contribution {
            id: "template.placeholder".to_owned(),
            kind: ContributionKind::Template,
            name: "模板占位".to_owned(),
            description: "示例模板贡献，仅用于验证插件边界；当前不会生成几何体或文件。".to_owned(),
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2e_plugin_api::PluginRegistry;

    #[test]
    fn demo_plugin_registers_one_template() {
        let mut registry = PluginRegistry::new();
        registry
            .register(&DemoPlugin)
            .expect("the built-in demo plugin must be valid");

        assert_eq!(registry.len(), 1);
        let plugin = &registry.plugins()[0];
        assert_eq!(plugin.manifest.id, "d2e.demo");
        assert_eq!(plugin.manifest.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(plugin.contributions.len(), 1);

        let templates: Vec<&Contribution> = plugin
            .contributions
            .iter()
            .filter(|c| c.kind == ContributionKind::Template)
            .collect();
        assert_eq!(templates.len(), 1);
        assert!(templates[0].name.contains("占位"));
    }

    #[test]
    fn manifest_is_populated() {
        let manifest = DemoPlugin.manifest();
        assert_eq!(manifest.name, "示例插件");
        assert!(!manifest.description.trim().is_empty());
    }
}
