use crate::safety::{detect_home_dir, find_git_repo_root, same_path};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;
use std::str::FromStr;

const NODE_LOCKFILES: &[&str] = &[
    "package-lock.json",
    "npm-shrinkwrap.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "bun.lock",
    "bun.lockb",
    "deno.lock",
];

const NODE_WORKSPACE_MARKERS: &[&str] = &[
    "package.json",
    "pnpm-workspace.yaml",
    "pnpm-workspace.yml",
    "lerna.json",
    "turbo.json",
    "nx.json",
    "rush.json",
];

/// Supported programming language / build ecosystems.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Ecosystem {
    Rust,
    Node,
    Python,
    Java,
    DotNet,
    Zig,
    Swift,
    Cpp,
}

/// Risk level of deleting a matched directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RiskLevel {
    /// Standard rebuildable dependency/build cache (safe for bulk selection).
    Safe,
    /// Directories like `dist/` or `build/` that may occasionally contain hand-edited
    /// or committed files. Excluded from bulk selection and default CLI clean.
    Caution,
}

impl Ecosystem {
    pub const ALL: &'static [Ecosystem] = &[
        Ecosystem::Rust,
        Ecosystem::Node,
        Ecosystem::Python,
        Ecosystem::Java,
        Ecosystem::DotNet,
        Ecosystem::Zig,
        Ecosystem::Swift,
        Ecosystem::Cpp,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Ecosystem::Rust => "rust",
            Ecosystem::Node => "node",
            Ecosystem::Python => "python",
            Ecosystem::Java => "java",
            Ecosystem::DotNet => "dotnet",
            Ecosystem::Zig => "zig",
            Ecosystem::Swift => "swift",
            Ecosystem::Cpp => "cpp",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Ecosystem::Rust => "Rust",
            Ecosystem::Node => "Node",
            Ecosystem::Python => "Python",
            Ecosystem::Java => "Java",
            Ecosystem::DotNet => ".NET",
            Ecosystem::Zig => "Zig",
            Ecosystem::Swift => "Swift",
            Ecosystem::Cpp => "C/C++",
        }
    }
}

impl fmt::Display for Ecosystem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_name())
    }
}

impl FromStr for Ecosystem {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "rust" | "rs" | "cargo" => Ok(Ecosystem::Rust),
            "node" | "nodejs" | "js" | "ts" | "javascript" | "typescript" => Ok(Ecosystem::Node),
            "python" | "py" => Ok(Ecosystem::Python),
            "java" | "kotlin" | "jvm" | "gradle" | "maven" => Ok(Ecosystem::Java),
            "dotnet" | ".net" | "csharp" | "cs" | "c#" => Ok(Ecosystem::DotNet),
            "zig" => Ok(Ecosystem::Zig),
            "swift" => Ok(Ecosystem::Swift),
            "cpp" | "c++" | "cmake" | "c" => Ok(Ecosystem::Cpp),
            other => Err(format!(
                "unknown ecosystem '{other}'. Supported: rust, node, python, java, dotnet, zig, swift, cpp"
            )),
        }
    }
}

/// Rule describing a cleanable build artifact directory guarded by project markers.
#[derive(Debug, Clone, Copy)]
pub struct ArtifactRule {
    pub ecosystem: Ecosystem,
    /// Directory name pattern. Supports a trailing `*` prefix match (e.g. `cmake-build-*`).
    pub dir_pattern: &'static str,
    /// Sibling files in the parent directory that confirm this directory belongs to a project.
    /// Supports leading `*.` extension globs (e.g. `*.csproj`).
    pub sibling_markers: &'static [&'static str],
    /// Files that must exist inside the artifact directory itself (e.g. `pyvenv.cfg` inside `.venv`).
    pub inside_markers: &'static [&'static str],
    pub risk: RiskLevel,
    pub description: &'static str,
}

impl ArtifactRule {
    pub fn matches_dir_name(&self, name: &str) -> bool {
        if let Some(prefix) = self.dir_pattern.strip_suffix('*') {
            name.starts_with(prefix)
        } else {
            name == self.dir_pattern
        }
    }

    pub fn has_sibling_marker_in(&self, parent_dir: &Path) -> bool {
        if self.sibling_markers.is_empty() {
            return true;
        }

        // Fast path: check exact filenames first without listing the whole directory.
        let mut has_wildcard = false;
        for marker in self.sibling_markers {
            if marker.starts_with("*.") {
                has_wildcard = true;
            } else if parent_dir.join(marker).is_file() {
                return true;
            }
        }

        if !has_wildcard {
            return false;
        }

        let Ok(read_dir) = std::fs::read_dir(parent_dir) else {
            return false;
        };

        for entry in read_dir.flatten() {
            let file_name = entry.file_name();
            let Some(name_str) = file_name.to_str() else {
                continue;
            };
            for marker in self.sibling_markers {
                if let Some(suffix) = marker.strip_prefix('*') {
                    if name_str.ends_with(suffix)
                        && name_str.len() > suffix.len()
                        && entry.path().is_file()
                    {
                        return true;
                    }
                }
            }
        }

        false
    }

    pub fn has_inside_marker_in(&self, artifact_dir: &Path) -> bool {
        if self.inside_markers.is_empty() {
            return true;
        }
        self.inside_markers
            .iter()
            .any(|marker| artifact_dir.join(marker).is_file())
    }

    pub fn matches(&self, dir_name: &str, parent_dir: &Path, artifact_dir: &Path) -> bool {
        self.matches_dir_name(dir_name)
            && self.has_sibling_marker_in(parent_dir)
            && self.has_inside_marker_in(artifact_dir)
    }

    pub fn marker_summary(&self) -> String {
        let mut parts = Vec::new();
        if !self.sibling_markers.is_empty() {
            parts.push(format!("sibling: {}", self.sibling_markers.join(", ")));
        }
        if !self.inside_markers.is_empty() {
            parts.push(format!("inside: {}", self.inside_markers.join(", ")));
        }
        parts.join("; ")
    }
}

/// Built-in multi-language artifact rules.
///
/// Every rule requires concrete project marker verification so similarly named user folders
/// (e.g. a plain `target/`, `build/`, or `.venv/` without markers) are never touched.
pub const BUILTIN_RULES: &[ArtifactRule] = &[
    // Rust
    ArtifactRule {
        ecosystem: Ecosystem::Rust,
        dir_pattern: "target",
        sibling_markers: &["Cargo.toml"],
        inside_markers: &[],
        risk: RiskLevel::Safe,
        description: "Cargo build artifacts",
    },
    // Node.js / JS / TS
    ArtifactRule {
        ecosystem: Ecosystem::Node,
        dir_pattern: "node_modules",
        sibling_markers: &["package.json"],
        inside_markers: &[],
        risk: RiskLevel::Safe,
        description: "Node.js dependencies",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Node,
        dir_pattern: ".next",
        sibling_markers: &["package.json"],
        inside_markers: &[],
        risk: RiskLevel::Safe,
        description: "Next.js build cache",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Node,
        dir_pattern: ".nuxt",
        sibling_markers: &["package.json"],
        inside_markers: &[],
        risk: RiskLevel::Safe,
        description: "Nuxt build cache",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Node,
        dir_pattern: ".svelte-kit",
        sibling_markers: &["package.json"],
        inside_markers: &[],
        risk: RiskLevel::Safe,
        description: "SvelteKit build cache",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Node,
        dir_pattern: ".turbo",
        sibling_markers: &["package.json"],
        inside_markers: &[],
        risk: RiskLevel::Safe,
        description: "Turborepo local cache",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Node,
        dir_pattern: ".parcel-cache",
        sibling_markers: &["package.json"],
        inside_markers: &[],
        risk: RiskLevel::Safe,
        description: "Parcel bundler cache",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Node,
        dir_pattern: "dist",
        sibling_markers: &["package.json"],
        inside_markers: &[],
        risk: RiskLevel::Caution,
        description: "JS/TS distribution output (review before deleting)",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Node,
        dir_pattern: "build",
        sibling_markers: &["package.json"],
        inside_markers: &[],
        risk: RiskLevel::Caution,
        description: "JS/TS build output (review before deleting)",
    },
    // Python (virtualenvs MUST contain pyvenv.cfg inside)
    ArtifactRule {
        ecosystem: Ecosystem::Python,
        dir_pattern: ".venv",
        sibling_markers: &[],
        inside_markers: &["pyvenv.cfg"],
        risk: RiskLevel::Safe,
        description: "Python virtual environment",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Python,
        dir_pattern: "venv",
        sibling_markers: &[],
        inside_markers: &["pyvenv.cfg"],
        risk: RiskLevel::Safe,
        description: "Python virtual environment",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Python,
        dir_pattern: ".pytest_cache",
        sibling_markers: &[
            "pyproject.toml",
            "requirements.txt",
            "setup.py",
            "pytest.ini",
        ],
        inside_markers: &[],
        risk: RiskLevel::Safe,
        description: "pytest cache",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Python,
        dir_pattern: ".mypy_cache",
        sibling_markers: &["pyproject.toml", "requirements.txt", "setup.py", "mypy.ini"],
        inside_markers: &[],
        risk: RiskLevel::Safe,
        description: "mypy type-check cache",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Python,
        dir_pattern: ".ruff_cache",
        sibling_markers: &["pyproject.toml", "ruff.toml", ".ruff.toml"],
        inside_markers: &[],
        risk: RiskLevel::Safe,
        description: "Ruff linter cache",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Python,
        dir_pattern: ".tox",
        sibling_markers: &["pyproject.toml", "tox.ini", "setup.py"],
        inside_markers: &[],
        risk: RiskLevel::Safe,
        description: "tox test environments",
    },
    // Java / Kotlin
    ArtifactRule {
        ecosystem: Ecosystem::Java,
        dir_pattern: "target",
        sibling_markers: &["pom.xml"],
        inside_markers: &[],
        risk: RiskLevel::Safe,
        description: "Maven build output",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Java,
        dir_pattern: ".gradle",
        sibling_markers: &[
            "build.gradle",
            "build.gradle.kts",
            "settings.gradle",
            "settings.gradle.kts",
        ],
        inside_markers: &[],
        risk: RiskLevel::Safe,
        description: "Gradle project cache",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Java,
        dir_pattern: "build",
        sibling_markers: &[
            "build.gradle",
            "build.gradle.kts",
            "settings.gradle",
            "settings.gradle.kts",
        ],
        inside_markers: &[],
        risk: RiskLevel::Caution,
        description: "Gradle build output (review before deleting)",
    },
    // .NET
    ArtifactRule {
        ecosystem: Ecosystem::DotNet,
        dir_pattern: "bin",
        sibling_markers: &["*.csproj", "*.fsproj", "*.vbproj"],
        inside_markers: &[],
        risk: RiskLevel::Safe,
        description: ".NET compiled binaries",
    },
    ArtifactRule {
        ecosystem: Ecosystem::DotNet,
        dir_pattern: "obj",
        sibling_markers: &["*.csproj", "*.fsproj", "*.vbproj"],
        inside_markers: &[],
        risk: RiskLevel::Safe,
        description: ".NET intermediate build objects",
    },
    // Zig
    ArtifactRule {
        ecosystem: Ecosystem::Zig,
        dir_pattern: ".zig-cache",
        sibling_markers: &["build.zig"],
        inside_markers: &[],
        risk: RiskLevel::Safe,
        description: "Zig build cache",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Zig,
        dir_pattern: "zig-cache",
        sibling_markers: &["build.zig"],
        inside_markers: &[],
        risk: RiskLevel::Safe,
        description: "Zig build cache",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Zig,
        dir_pattern: "zig-out",
        sibling_markers: &["build.zig"],
        inside_markers: &[],
        risk: RiskLevel::Safe,
        description: "Zig build output",
    },
    // Swift
    ArtifactRule {
        ecosystem: Ecosystem::Swift,
        dir_pattern: ".build",
        sibling_markers: &["Package.swift"],
        inside_markers: &[],
        risk: RiskLevel::Safe,
        description: "SwiftPM build artifacts",
    },
    // C/C++ (CMake)
    ArtifactRule {
        ecosystem: Ecosystem::Cpp,
        dir_pattern: "cmake-build-*",
        sibling_markers: &["CMakeLists.txt"],
        inside_markers: &[],
        risk: RiskLevel::Caution,
        description: "CMake build directory (review before deleting)",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Cpp,
        dir_pattern: "build",
        sibling_markers: &["CMakeLists.txt"],
        inside_markers: &[],
        risk: RiskLevel::Caution,
        description: "CMake build directory (review before deleting)",
    },
];

/// System or VCS directories that should never be traversed.
pub fn should_skip_dir(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | ".hg"
            | ".svn"
            | ".idea"
            | ".vscode"
            | "$RECYCLE.BIN"
            | "System Volume Information"
    )
}

/// Checks if a directory matches any built-in artifact rule (name + sibling/inside markers).
pub fn match_artifact(
    dir_name: &str,
    parent_dir: &Path,
    artifact_dir: &Path,
) -> Option<&'static ArtifactRule> {
    BUILTIN_RULES
        .iter()
        .find(|rule| rule.matches(dir_name, parent_dir, artifact_dir))
}

/// Returns `true` if `dir` directly contains a Node.js package manager lockfile.
fn has_node_lockfile(dir: &Path) -> bool {
    NODE_LOCKFILES
        .iter()
        .any(|lockfile| dir.join(lockfile).is_file())
}

/// Returns `true` if `dir` looks like a Node.js project or monorepo workspace root.
fn has_node_workspace_marker(dir: &Path) -> bool {
    NODE_WORKSPACE_MARKERS
        .iter()
        .any(|marker| dir.join(marker).is_file())
}

/// Returns `true` if `project_root` has a Node.js lockfile locally, or is a workspace
/// sub-package whose enclosing workspace root (bounded by the Git repo root or below
/// the user's home directory) contains a lockfile.
pub fn has_node_lockfile_in_project_or_workspace(project_root: &Path) -> bool {
    if has_node_lockfile(project_root) {
        return true;
    }

    let git_root = find_git_repo_root(project_root);
    let home_dir = detect_home_dir();

    let mut current = project_root.parent();
    while let Some(anc) = current {
        // Without a Git boundary, do not walk into or above the user's home directory.
        if git_root.is_none() && home_dir.as_deref().is_some_and(|h| same_path(anc, h)) {
            break;
        }

        if has_node_lockfile(anc) && has_node_workspace_marker(anc) {
            return true;
        }

        if git_root.as_deref().is_some_and(|g| same_path(anc, g)) {
            break;
        }

        current = anc.parent();
    }

    false
}

/// Computes the effective risk level and description for a matched artifact directory.
///
/// Specifically, `node_modules/` without a lockfile in the project or enclosing workspace
/// root is downgraded to `RiskLevel::Caution`.
pub fn effective_risk_and_description(
    rule: &ArtifactRule,
    project_root: &Path,
) -> (RiskLevel, &'static str) {
    if rule.ecosystem == Ecosystem::Node
        && rule.dir_pattern == "node_modules"
        && !has_node_lockfile_in_project_or_workspace(project_root)
    {
        return (
            RiskLevel::Caution,
            "Node.js dependencies (no lockfile found; review before deleting)",
        );
    }

    (rule.risk, rule.description)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn matches_rust_target_only_with_cargo_toml() {
        let dir = tempdir().unwrap();
        let target = dir.path().join("target");
        fs::create_dir(&target).unwrap();

        assert!(match_artifact("target", dir.path(), &target).is_none());

        fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"demo\"\n",
        )
        .unwrap();
        let rule = match_artifact("target", dir.path(), &target).expect("should match Rust rule");
        assert_eq!(rule.ecosystem, Ecosystem::Rust);
        assert_eq!(rule.risk, RiskLevel::Safe);
    }

    #[test]
    fn matches_python_venv_only_when_pyvenv_cfg_exists_inside() {
        let dir = tempdir().unwrap();
        let venv = dir.path().join(".venv");
        fs::create_dir(&venv).unwrap();
        fs::write(dir.path().join("pyproject.toml"), "[project]\nname = \"x\"").unwrap();

        // Even with pyproject.toml, .venv without pyvenv.cfg must NOT match!
        assert!(match_artifact(".venv", dir.path(), &venv).is_none());

        fs::write(venv.join("pyvenv.cfg"), "home = /usr/bin\n").unwrap();
        let rule = match_artifact(".venv", dir.path(), &venv).expect("should match Python venv");
        assert_eq!(rule.ecosystem, Ecosystem::Python);
        assert_eq!(rule.risk, RiskLevel::Safe);
    }

    #[test]
    fn marks_dist_and_build_as_caution() {
        let dir = tempdir().unwrap();
        let dist = dir.path().join("dist");
        let build = dir.path().join("build");
        fs::create_dir(&dist).unwrap();
        fs::create_dir(&build).unwrap();
        fs::write(dir.path().join("package.json"), "{}").unwrap();

        assert_eq!(
            match_artifact("dist", dir.path(), &dist).unwrap().risk,
            RiskLevel::Caution
        );
        assert_eq!(
            match_artifact("build", dir.path(), &build).unwrap().risk,
            RiskLevel::Caution
        );
    }

    #[test]
    fn distinguishes_rust_and_maven_target() {
        let dir = tempdir().unwrap();
        let target = dir.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::write(dir.path().join("pom.xml"), "<project/>").unwrap();

        let rule = match_artifact("target", dir.path(), &target).expect("should match Maven");
        assert_eq!(rule.ecosystem, Ecosystem::Java);
    }

    #[test]
    fn matches_dotnet_wildcard_marker() {
        let dir = tempdir().unwrap();
        let obj = dir.path().join("obj");
        fs::create_dir(&obj).unwrap();
        fs::write(dir.path().join("MyApp.csproj"), "<Project/>").unwrap();

        let rule = match_artifact("obj", dir.path(), &obj).expect("should match .NET obj");
        assert_eq!(rule.ecosystem, Ecosystem::DotNet);
    }
}
