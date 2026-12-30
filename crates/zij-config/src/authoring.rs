//! Safe scaffolding for workspace-local skills and slash commands.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(serde::Deserialize)]
#[serde(default)]
struct SkillFrontmatter {
    description: String,
}

impl Default for SkillFrontmatter {
    fn default() -> Self {
        Self { description: String::new() }
    }
}

const MAX_NAME_LEN: usize = 80;

fn validate_component(value: &str, kind: &str) -> io::Result<()> {
    if value.is_empty()
        || value.len() > MAX_NAME_LEN
        || value == "."
        || value == ".."
        || value.contains('/')
        || value.contains('\\')
        || value.chars().any(|character| character.is_control())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid {kind} name `{value}`"),
        ));
    }
    Ok(())
}

fn validate_relative_name<'a>(value: &'a str, kind: &str) -> io::Result<Vec<&'a str>> {
    let parts = value.split('/').collect::<Vec<_>>();
    if parts.is_empty()
        || parts.len() > 8
        || parts.iter().any(|part| validate_component(part, kind).is_err())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid {kind} name `{value}`"),
        ));
    }
    Ok(parts)
}

fn write_new(path: &Path, contents: &str) -> io::Result<PathBuf> {
    if path.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} already exists", path.display()),
        ));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, contents)?;
    Ok(path.to_path_buf())
}

/// Create a workspace-local skill scaffold.
pub fn create_skill(workspace: &Path, name: &str, description: &str) -> io::Result<PathBuf> {
    let parts = validate_relative_name(name, "skill")?;
    let path = parts.iter().fold(workspace.join("skills"), |root, part| root.join(part));
    let file = path.join("SKILL.md");
    let description = description.trim();
    let body = format!(
        "+++\nname = \"{}\"\ndescription = \"{}\"\ntools = []\nautoinvoke = true\n+++\n\n# {}\n\nDescribe when this skill should be used and the instructions it provides.\n",
        escape_toml(name),
        escape_toml(description),
        name,
    );
    write_new(&file, &body)
}

/// Create a workspace-local slash-command scaffold.
pub fn create_command(workspace: &Path, name: &str, description: &str) -> io::Result<PathBuf> {
    let parts = validate_relative_name(name, "command")?;
    let relative = parts.iter().fold(PathBuf::new(), |mut path, part| {
        path.push(part);
        path
    });
    let file = workspace.join("commands").join(relative).with_extension("md");
    let body = format!(
        "+++\ndescription = \"{}\"\n# agent = \"general\"\n# model = \"provider/model\"\n# subagent = false\n+++\n\nDescribe the prompt this command should send. Use $ARGUMENTS or $1..$9 to include user input.\n",
        escape_toml(description.trim()),
    );
    write_new(&file, &body)
}

/// Validate a skill scaffold and return its path.
pub fn check_skill(workspace: &Path, name: &str) -> io::Result<PathBuf> {
    let parts = validate_relative_name(name, "skill")?;
    let path = parts.iter().fold(workspace.join("skills"), |root, part| root.join(part));
    let file = path.join("SKILL.md");
    let text = fs::read_to_string(&file)?;
    let parsed = neurust_core::config::markdown::parse_toml(&text);
    if parsed.body.trim().is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "skill body is empty"));
    }
    let metadata: SkillFrontmatter = parsed
        .data
        .deserialize()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if metadata.description.trim().is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "skill description is missing"));
    }
    Ok(file)
}

/// Validate a slash command scaffold and return its path.
pub fn check_command(workspace: &Path, name: &str) -> io::Result<PathBuf> {
    let parts = validate_relative_name(name, "command")?;
    let relative = parts.iter().fold(PathBuf::new(), |mut path, part| {
        path.push(part);
        path
    });
    let file = workspace.join("commands").join(relative).with_extension("md");
    let text = fs::read_to_string(&file)?;
    let parsed = neurust_core::config::markdown::parse_toml(&text);
    if parsed.body.trim().is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "command body is empty"));
    }
    Ok(file)
}

fn escape_toml(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_discoverable_skill_and_command_files() {
        let root = tempfile::tempdir().unwrap();
        let skill = create_skill(root.path(), "release/check", "Review releases").unwrap();
        let command = create_command(root.path(), "review/diff", "Review a diff").unwrap();
        assert!(skill.ends_with("skills/release/check/SKILL.md"));
        assert!(command.ends_with("commands/review/diff.md"));
        assert!(
            std::fs::read_to_string(skill).unwrap().contains("description = \"Review releases\"")
        );
        assert!(std::fs::read_to_string(command).unwrap().contains("$ARGUMENTS"));
    }

    #[test]
    fn refuses_traversal_and_overwrite() {
        let root = tempfile::tempdir().unwrap();
        assert!(create_skill(root.path(), "../escape", "bad").is_err());
        let path = create_command(root.path(), "review", "one").unwrap();
        assert_eq!(
            create_command(root.path(), "review", "two").unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert!(path.exists());
    }

    #[test]
    fn checks_created_assets() {
        let root = tempfile::tempdir().unwrap();
        create_skill(root.path(), "review", "Review changes").unwrap();
        create_command(root.path(), "review", "Review changes").unwrap();
        assert!(check_skill(root.path(), "review").unwrap().is_file());
        assert!(check_command(root.path(), "review").unwrap().is_file());
    }
}
