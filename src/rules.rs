use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;
use std::str::FromStr;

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

/// Rule describing a cleanable build artifact directory guarded by sibling project markers.
#[derive(Debug, Clone, Copy)]
pub struct ArtifactRule {
    pub ecosystem: Ecosystem,
    /// Directory name pattern. Supports a trailing `*` prefix match (e.g. `cmake-build-*`).
    pub dir_pattern: &'static str,
    /// Sibling files in the parent directory that confirm this directory belongs to a project.
    /// Supports leading `*.` extension globs (e.g. `*.csproj`).
    pub markers: &'static [&'static str],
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

    pub fn has_marker_in(&self, parent_dir: &Path) -> bool {
        // Fast path: check exact filenames first without listing the whole directory.
        let mut has_wildcard = false;
        for marker in self.markers {
            if marker.starts_with("*.") {
                has_wildcard = true;
            } else if parent_dir.join(marker).exists() {
                return true;
            }
        }

        if !has_wildcard {
            return false;
        }

        // Slow path: inspect directory entries only for extension wildcards like `*.csproj`.
        let Ok(read_dir) = std::fs::read_dir(parent_dir) else {
            return false;
        };

        for entry in read_dir.flatten() {
            let file_name = entry.file_name();
            let Some(name_str) = file_name.to_str() else {
                continue;
            };
            for marker in self.markers {
                if let Some(suffix) = marker.strip_prefix('*') {
                    if name_str.ends_with(suffix) && name_str.len() > suffix.len() {
                        return true;
                    }
                }
            }
        }

        false
    }
}

/// Built-in multi-language artifact rules.
///
/// Order matters when two ecosystems share an artifact directory name (e.g. `target` in Rust vs Maven),
/// because each rule validates its own project marker file(s) in the parent directory.
pub const BUILTIN_RULES: &[ArtifactRule] = &[
    // Rust
    ArtifactRule {
        ecosystem: Ecosystem::Rust,
        dir_pattern: "target",
        markers: &["Cargo.toml"],
        description: "Cargo build artifacts",
    },
    // Node.js / JS / TS
    ArtifactRule {
        ecosystem: Ecosystem::Node,
        dir_pattern: "node_modules",
        markers: &["package.json"],
        description: "Node.js dependencies",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Node,
        dir_pattern: ".next",
        markers: &["package.json"],
        description: "Next.js build cache",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Node,
        dir_pattern: ".nuxt",
        markers: &["package.json"],
        description: "Nuxt build cache",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Node,
        dir_pattern: ".svelte-kit",
        markers: &["package.json"],
        description: "SvelteKit build cache",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Node,
        dir_pattern: ".turbo",
        markers: &["package.json"],
        description: "Turborepo local cache",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Node,
        dir_pattern: ".parcel-cache",
        markers: &["package.json"],
        description: "Parcel bundler cache",
    },
    // Python
    ArtifactRule {
        ecosystem: Ecosystem::Python,
        dir_pattern: ".venv",
        markers: &["pyproject.toml", "requirements.txt", "setup.py", "Pipfile"],
        description: "Python virtual environment",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Python,
        dir_pattern: "venv",
        markers: &["pyproject.toml", "requirements.txt", "setup.py", "Pipfile"],
        description: "Python virtual environment",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Python,
        dir_pattern: ".pytest_cache",
        markers: &["pyproject.toml", "requirements.txt", "setup.py", "pytest.ini"],
        description: "pytest cache",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Python,
        dir_pattern: ".mypy_cache",
        markers: &["pyproject.toml", "requirements.txt", "setup.py", "mypy.ini"],
        description: "mypy type-check cache",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Python,
        dir_pattern: ".ruff_cache",
        markers: &["pyproject.toml", "ruff.toml", ".ruff.toml"],
        description: "Ruff linter cache",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Python,
        dir_pattern: ".tox",
        markers: &["pyproject.toml", "tox.ini", "setup.py"],
        description: "tox test environments",
    },
    // Java / Kotlin
    ArtifactRule {
        ecosystem: Ecosystem::Java,
        dir_pattern: "target",
        markers: &["pom.xml"],
        description: "Maven build output",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Java,
        dir_pattern: "build",
        markers: &[
            "build.gradle",
            "build.gradle.kts",
            "settings.gradle",
            "settings.gradle.kts",
        ],
        description: "Gradle build output",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Java,
        dir_pattern: ".gradle",
        markers: &[
            "build.gradle",
            "build.gradle.kts",
            "settings.gradle",
            "settings.gradle.kts",
        ],
        description: "Gradle project cache",
    },
    // .NET
    ArtifactRule {
        ecosystem: Ecosystem::DotNet,
        dir_pattern: "bin",
        markers: &["*.csproj", "*.fsproj", "*.vbproj"],
        description: ".NET compiled binaries",
    },
    ArtifactRule {
        ecosystem: Ecosystem::DotNet,
        dir_pattern: "obj",
        markers: &["*.csproj", "*.fsproj", "*.vbproj"],
        description: ".NET intermediate build objects",
    },
    // Zig
    ArtifactRule {
        ecosystem: Ecosystem::Zig,
        dir_pattern: ".zig-cache",
        markers: &["build.zig"],
        description: "Zig build cache",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Zig,
        dir_pattern: "zig-cache",
        markers: &["build.zig"],
        description: "Zig build cache",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Zig,
        dir_pattern: "zig-out",
        markers: &["build.zig"],
        description: "Zig build output",
    },
    // Swift
    ArtifactRule {
        ecosystem: Ecosystem::Swift,
        dir_pattern: ".build",
        markers: &["Package.swift"],
        description: "SwiftPM build artifacts",
    },
    // C/C++ (CMake)
    ArtifactRule {
        ecosystem: Ecosystem::Cpp,
        dir_pattern: "cmake-build-*",
        markers: &["CMakeLists.txt"],
        description: "CMake build directory",
    },
    ArtifactRule {
        ecosystem: Ecosystem::Cpp,
        dir_pattern: "build",
        markers: &["CMakeLists.txt"],
        description: "CMake build directory",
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

/// Checks if a directory matches any built-in artifact rule (both name and parent marker).
pub fn match_artifact(dir_name: &str, parent_dir: &Path) -> Option<&'static ArtifactRule> {
    BUILTIN_RULES
        .iter()
        .find(|rule| rule.matches_dir_name(dir_name) && rule.has_marker_in(parent_dir))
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

        // Without Cargo.toml, `target` must not be treated as a Rust artifact.
        assert!(match_artifact("target", dir.path()).is_none());

        fs::write(dir.path().join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        let rule = match_artifact("target", dir.path()).expect("should match Rust rule");
        assert_eq!(rule.ecosystem, Ecosystem::Rust);
    }

    #[test]
    fn distinguishes_rust_and_maven_target() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("pom.xml"), "<project/>").unwrap();

        let rule = match_artifact("target", dir.path()).expect("should match Java/Maven rule");
        assert_eq!(rule.ecosystem, Ecosystem::Java);
    }

    #[test]
    fn matches_dotnet_wildcard_marker() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("MyApp.csproj"), "<Project/>").unwrap();

        let rule = match_artifact("obj", dir.path()).expect("should match .NET obj");
        assert_eq!(rule.ecosystem, Ecosystem::DotNet);
    }

    #[test]
    fn matches_cmake_prefix_pattern() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("CMakeLists.txt"), "cmake_minimum_required(VERSION 3.20)")
            .unwrap();

        let rule = match_artifact("cmake-build-debug", dir.path()).expect("should match CMake");
        assert_eq!(rule.ecosystem, Ecosystem::Cpp);
    }

    #[test]
    fn parses_ecosystem_aliases() {
        assert_eq!("rs".parse::<Ecosystem>().unwrap(), Ecosystem::Rust);
        assert_eq!("typescript".parse::<Ecosystem>().unwrap(), Ecosystem::Node);
        assert_eq!("py".parse::<Ecosystem>().unwrap(), Ecosystem::Python);
        assert_eq!("c++".parse::<Ecosystem>().unwrap(), Ecosystem::Cpp);
        assert!("unknown_lang".parse::<Ecosystem>().is_err());
    }
}
