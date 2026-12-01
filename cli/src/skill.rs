use std::{
    fs,
    path::{Path, PathBuf},
};

use crate::{
    args::{SkillInstall, SkillTarget},
    failure::Failure,
};

const SKILL: &str = include_str!("../skills/whatomato/SKILL.md");

pub fn install(spec: &SkillInstall) -> Result<Vec<PathBuf>, Failure> {
    let cwd = std::env::current_dir().map_err(Failure::message)?;
    let home = etcetera::home_dir().map_err(Failure::message)?;
    let targets = if spec.targets.is_empty() {
        vec![SkillTarget::Agents]
    } else {
        spec.targets.clone()
    };
    let mut wrote = Vec::new();
    for target in targets {
        let dir = skill_dir(&cwd, &home, spec.global, target);
        let skill = dir.join("SKILL.md");
        write(&skill, SKILL)?;
        wrote.push(skill);
        if target == SkillTarget::Claude {
            let manifest = dir.join(".claude-plugin").join("plugin.json");
            write(
                &manifest,
                &format!(
                    "{{\n  \"name\": \"whatomato\",\n  \"description\": \"Send and read WhatsApp through the whatomato command.\",\n  \"version\": \"{}\"\n}}\n",
                    env!("CARGO_PKG_VERSION")
                ),
            )?;
            wrote.push(manifest);
        }
    }
    Ok(wrote)
}

fn skill_dir(cwd: &Path, home: &Path, global: bool, target: SkillTarget) -> PathBuf {
    let base = if global { home } else { cwd };
    match (target, global) {
        (SkillTarget::Agents | SkillTarget::Antigravity, false) => {
            base.join(".agents").join("skills").join("whatomato")
        }
        (SkillTarget::Agents, true) => home.join(".agents").join("skills").join("whatomato"),
        (SkillTarget::Claude, _) => base.join(".claude").join("skills").join("whatomato"),
        (SkillTarget::Antigravity, true) => home
            .join(".gemini")
            .join("config")
            .join("skills")
            .join("whatomato"),
    }
}

fn write(path: &Path, text: &str) -> Result<(), Failure> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(Failure::message)?;
    }
    fs::write(path, text).map_err(Failure::message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_agent_has_the_directory_its_docs_name() {
        let cwd = Path::new("/work");
        let home = Path::new("/home/ada");
        assert_eq!(
            skill_dir(cwd, home, false, SkillTarget::Agents),
            PathBuf::from("/work/.agents/skills/whatomato")
        );
        assert_eq!(
            skill_dir(cwd, home, true, SkillTarget::Agents),
            PathBuf::from("/home/ada/.agents/skills/whatomato")
        );
        assert_eq!(
            skill_dir(cwd, home, false, SkillTarget::Claude),
            PathBuf::from("/work/.claude/skills/whatomato")
        );
        assert_eq!(
            skill_dir(cwd, home, true, SkillTarget::Antigravity),
            PathBuf::from("/home/ada/.gemini/config/skills/whatomato")
        );
        assert_eq!(
            skill_dir(cwd, home, false, SkillTarget::Antigravity),
            PathBuf::from("/work/.agents/skills/whatomato")
        );
    }
}
