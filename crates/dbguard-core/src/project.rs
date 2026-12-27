//! Looks at a project folder for ways around DBGuard: passwords in `.env`
//! files, deployments that run migrations by themselves, and other database
//! tools for agents. It only reads files, and never shows a password.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use serde::Serialize;

use crate::{
    Result,
    env_files::{self, Found},
    model::Connection,
};

const MAX_BYTES: u64 = 1024 * 1024;

/// Commands that change a database. The flag says whether it can also delete
/// data without asking.
const COMMANDS: &[(&str, bool)] = &[
    ("prisma migrate deploy", false),
    ("prisma migrate reset", true),
    ("prisma migrate dev", true),
    ("prisma db push", true),
    ("prisma db execute", true),
    ("drizzle-kit push", true),
    ("drizzle-kit migrate", false),
    ("supabase db push", false),
    ("supabase db reset", true),
    ("supabase migration up", false),
    ("sequelize db:migrate", false),
    ("sequelize-cli db:migrate", false),
    ("knex migrate:latest", false),
    ("typeorm migration:run", false),
    ("typeorm schema:sync", true),
    ("alembic upgrade", false),
    ("manage.py migrate", false),
    ("rails db:migrate", false),
    ("rake db:migrate", false),
    ("artisan migrate", false),
    ("flyway migrate", false),
    ("dbmate up", false),
    ("dbmate migrate", false),
    ("mikro-orm migration:up", false),
    ("liquibase update", false),
    ("goose up", false),
    ("diesel migration run", false),
    ("sqlx migrate run", false),
    ("sequelize db:drop", true),
    ("knex migrate:rollback", true),
    ("typeorm schema:drop", true),
    ("rails db:reset", true),
    ("rails db:schema:load", true),
    ("artisan migrate:fresh", true),
    ("artisan migrate:refresh", true),
    ("wrangler d1 migrations apply", false),
];

/// Scripts that services and package managers run without being asked.
const AUTOMATIC: &[&str] = &[
    "build",
    "prebuild",
    "postbuild",
    "start",
    "prestart",
    "install",
    "preinstall",
    "postinstall",
    "prepare",
    "deploy",
    "predeploy",
    "release",
    "vercel-build",
    "heroku-postbuild",
    "railway-build",
    "render-build",
];

/// Words in the name or command of an MCP server that opens a database.
const DATABASE_WORDS: &[&str] = &[
    "postgres",
    "mysql",
    "mariadb",
    "sqlite",
    "mongodb",
    "mssql",
    "supabase",
    "neon",
    "planetscale",
    "prisma",
    "dbhub",
    "sqlserver",
    "database",
];

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Automatic {
    /// Where it was found, such as `.github/workflows/deploy.yml`.
    pub file: String,
    pub command: String,
    pub can_delete: bool,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct OtherServer {
    pub file: String,
    pub name: String,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub folder: PathBuf,
    /// Why the folder could not be checked.
    pub problem: Option<String>,
    pub branch: Option<String>,
    pub frameworks: Vec<String>,
    pub orms: Vec<String>,
    /// Services and files that put this project online.
    pub deployments: Vec<String>,
    /// Databases that Docker starts for this project.
    pub docker: Vec<String>,
    pub passwords: Vec<Found>,
    pub automatic: Vec<Automatic>,
    pub servers: Vec<OtherServer>,
    /// The id of the database that the user said this project belongs to.
    pub home: Option<String>,
    /// That database is production, and the branch is not one for it.
    pub away: bool,
}

/// The branch that is checked out in the folder, or in one above it.
pub fn branch(folder: &Path) -> Option<String> {
    let git = folder
        .ancestors()
        .map(|f| f.join(".git"))
        .find(|g| g.exists())?;
    let git = match git.is_file() {
        false => git,
        // A worktree points to its real folder.
        true => {
            let text = std::fs::read_to_string(&git).ok()?;
            let real = PathBuf::from(text.strip_prefix("gitdir:")?.trim());
            git.parent()?.join(real)
        }
    };
    let head = std::fs::read_to_string(git.join("HEAD")).ok()?;
    Some(head.trim().strip_prefix("ref: refs/heads/")?.to_owned())
}

/// Whether finished work usually ends up on this branch.
pub fn is_main(branch: &str) -> bool {
    ["main", "master", "production", "prod", "trunk", "release"].contains(&branch)
        || branch.starts_with("release/")
}

fn deployment(file: &str) -> Option<&'static str> {
    let name = file.rsplit('/').next().unwrap_or(file);
    let is_yaml = name.ends_with(".yml") || name.ends_with(".yaml");
    Some(match name {
        "vercel.json" => "Vercel",
        "netlify.toml" => "Netlify",
        "railway.json" | "railway.toml" => "Railway",
        "render.yaml" => "Render",
        "fly.toml" => "Fly.io",
        "Procfile" => "Heroku",
        ".gitlab-ci.yml" => "GitLab CI",
        "bitbucket-pipelines.yml" => "Bitbucket",
        "azure-pipelines.yml" => "Azure Pipelines",
        "Jenkinsfile" => "Jenkins",
        "cloudbuild.yaml" | "cloudbuild.yml" => "Google Cloud Build",
        "app.yaml" => "Google App Engine",
        "wrangler.toml" | "wrangler.json" | "wrangler.jsonc" => "Cloudflare",
        "amplify.yml" => "AWS Amplify",
        "buildspec.yml" | "buildspec.yaml" => "AWS CodeBuild",
        "nixpacks.toml" => "Nixpacks",
        ".drone.yml" => "Drone",
        ".travis.yml" => "Travis CI",
        "sst.config.ts" => "SST",
        "Dockerfile" => "Docker",
        _ if is_yaml && file.contains(".github/workflows/") => "GitHub Actions",
        _ if is_yaml && file.contains(".circleci/") => "CircleCI",
        _ if is_yaml && file.contains(".buildkite/") => "Buildkite",
        _ if is_yaml && file.contains(".do/") => "DigitalOcean",
        _ => return None,
    })
}

/// The database commands in one line, such as `npx prisma migrate deploy`.
fn commands(line: &str) -> impl Iterator<Item = &'static (&'static str, bool)> {
    let line = line.trim();
    let line = if line.starts_with(['#', ';']) || line.starts_with("//") {
        ""
    } else {
        line
    };
    // Dockerfiles write ["npx", "prisma", "migrate", "deploy"].
    let line = line.replace(['"', '\'', ',', '[', ']'], " ");
    let words: Vec<_> = line.split_whitespace().collect();
    let line = format!(" {} ", words.join(" "));
    COMMANDS.iter().filter(move |(command, _)| {
        line.contains(&format!(" {command} ")) || line.contains(&format!("/{command} "))
    })
}

/// Whether a line starts the script of package.json with this name.
fn starts_script(line: &str, script: &str) -> bool {
    let words: Vec<_> = line
        .split(|c: char| c.is_whitespace() || "\"',;&|()[]".contains(c))
        .filter(|w| !w.is_empty())
        .collect();
    words
        .windows(2)
        .any(|w| w[1] == script && ["run", "yarn", "pnpm", "bun"].contains(&w[0]))
}

struct Reader {
    report: Report,
    /// Each package.json: its place, and its scripts.
    packages: Vec<(String, BTreeMap<String, String>)>,
    deployments: Vec<(String, String)>,
    known: BTreeSet<&'static str>,
}

impl Reader {
    fn add(&mut self, file: String, found: &(&'static str, bool)) {
        let one = Automatic {
            file,
            command: found.0.to_owned(),
            can_delete: found.1,
        };
        if !self.report.automatic.contains(&one) {
            self.report.automatic.push(one);
        }
    }

    fn package(&mut self, file: &str, text: &str) {
        let Ok(json) = serde_json::from_str::<serde_json::Value>(text) else {
            return;
        };
        let has = |name: &str| {
            ["dependencies", "devDependencies"]
                .iter()
                .any(|list| json[*list].get(name).is_some())
        };
        for (package, name) in [
            ("next", "Next.js"),
            ("nuxt", "Nuxt"),
            ("@remix-run/react", "Remix"),
            ("@sveltejs/kit", "SvelteKit"),
            ("astro", "Astro"),
            ("@nestjs/core", "NestJS"),
            ("express", "Express"),
            ("hono", "Hono"),
            ("fastify", "Fastify"),
        ] {
            if has(package) {
                self.known.insert(name);
            }
        }
        for (package, name) in [
            ("prisma", "Prisma"),
            ("@prisma/client", "Prisma"),
            ("drizzle-orm", "Drizzle"),
            ("typeorm", "TypeORM"),
            ("sequelize", "Sequelize"),
            ("knex", "Knex"),
            ("kysely", "Kysely"),
            ("mongoose", "Mongoose"),
            ("@supabase/supabase-js", "Supabase"),
        ] {
            if has(package) && !self.report.orms.iter().any(|o| o == name) {
                self.report.orms.push(name.into());
            }
        }
        let scripts = json["scripts"].as_object().into_iter().flatten();
        let scripts = scripts.filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())));
        self.packages.push((file.to_owned(), scripts.collect()));
    }

    fn servers(&mut self, file: &str, text: &str) {
        for name in database_servers(text) {
            self.report.servers.push(OtherServer {
                file: file.to_owned(),
                name,
            });
        }
    }

    fn file(&mut self, file: &str, name: &str, path: &Path) {
        let is_server_list = [
            ".mcp.json",
            ".cursor/mcp.json",
            ".vscode/mcp.json",
            ".gemini/settings.json",
            "opencode.json",
            ".codex/config.toml",
            "opencode.jsonc",
            ".kiro/settings/mcp.json",
            ".zed/settings.json",
            ".windsurf/mcp.json",
            ".devin/mcp_config.json",
            ".agents/mcp_config.json",
            ".devin/mcp_config.local.json",
            ".roo/mcp.json",
        ]
        .iter()
        .any(|known| file == *known || file.ends_with(&format!("/{known}")));
        let service = deployment(file);
        let is_compose = (name.starts_with("docker-compose") || name.starts_with("compose."))
            && (name.ends_with(".yml") || name.ends_with(".yaml"));
        let is_package = name == "package.json";
        let python = ["requirements.txt", "pyproject.toml"].contains(&name);
        match name {
            "manage.py" => _ = self.known.insert("Django"),
            "artisan" => _ = self.known.insert("Laravel"),
            "Gemfile" => _ = self.known.insert("Ruby"),
            _ => {}
        }
        if !(is_server_list || service.is_some() || is_compose || is_package || python) {
            return;
        }
        let small = path.metadata().is_ok_and(|m| m.len() <= MAX_BYTES);
        let Some(text) = small.then(|| std::fs::read_to_string(path).ok()).flatten() else {
            return;
        };
        if is_server_list {
            self.servers(file, &text);
        }
        if is_package {
            self.package(file, &text);
        }
        if python {
            let text = text.to_lowercase();
            for (word, name) in [("fastapi", "FastAPI"), ("flask", "Flask")] {
                if text.contains(word) {
                    self.known.insert(name);
                }
            }
            if text.contains("sqlalchemy") && !self.report.orms.iter().any(|o| o == "SQLAlchemy") {
                self.report.orms.push("SQLAlchemy".into());
            }
        }
        if is_compose {
            for line in text.lines() {
                if let Some(image) = line.trim().strip_prefix("image:") {
                    let image = image.trim().trim_matches(['"', '\'']);
                    if DATABASE_WORDS.iter().any(|w| image.contains(w)) || image.contains("mongo") {
                        self.report.docker.push(image.to_owned());
                    }
                }
            }
        }
        if let Some(service) = service {
            if !self.report.deployments.iter().any(|d| d == service) {
                self.report.deployments.push(service.into());
            }
            self.deployments.push((file.to_owned(), text));
        }
    }

    /// Follows scripts that start other scripts, then lists what runs by itself.
    fn finish(mut self) -> Report {
        for (file, text) in std::mem::take(&mut self.deployments) {
            for line in text.lines() {
                for found in commands(line) {
                    self.add(file.clone(), found);
                }
            }
            for (_, scripts) in self.packages.clone() {
                for script in scripts.keys() {
                    if text.lines().any(|line| starts_script(line, script)) {
                        for found in reached(&scripts, script) {
                            self.add(format!("{file}, script {script}"), found);
                        }
                    }
                }
            }
        }
        for (file, scripts) in std::mem::take(&mut self.packages) {
            for script in AUTOMATIC.iter().filter(|s| scripts.contains_key(**s)) {
                for found in reached(&scripts, script) {
                    self.add(format!("{file}, script {script}"), found);
                }
            }
        }
        self.report.frameworks = self.known.iter().map(|n| (*n).to_owned()).collect();
        self.report
    }
}

fn reached(scripts: &BTreeMap<String, String>, first: &str) -> Vec<&'static (&'static str, bool)> {
    let (mut open, mut seen) = (vec![first.to_owned()], BTreeSet::new());
    let mut found = Vec::new();
    while let Some(name) = open.pop() {
        let Some(text) = scripts.get(&name) else {
            continue;
        };
        if !seen.insert(name) {
            continue;
        }
        for part in text.split("&&").flat_map(|p| p.split([';', '|'])) {
            found.extend(commands(part));
        }
        open.extend(scripts.keys().filter(|s| starts_script(text, s)).cloned());
    }
    found
}

/// The names of servers in an agent's settings that open a database themselves.
pub fn database_servers(text: &str) -> Vec<String> {
    let opens = |name: &str, entry: &str| {
        let all = format!("{name} {entry}").to_lowercase();
        !all.contains("dbguard") && DATABASE_WORDS.iter().any(|word| all.contains(word))
    };
    if let Ok(json) = serde_json::from_str::<serde_json::Value>(text) {
        let mut names = Vec::new();
        for list in [
            &json["mcpServers"],
            &json["servers"],
            &json["mcp"],
            &json["mcp"]["servers"], // OpenCode 2
            &json["context_servers"],
        ] {
            for (name, entry) in list.as_object().into_iter().flatten() {
                // Only what starts it. Its other settings can hold any word.
                let start = format!("{} {} {}", entry["command"], entry["args"], entry["url"]);
                if opens(name, &start) {
                    names.push(name.clone());
                }
            }
        }
        return names;
    }
    let Ok(toml) = text.parse::<toml_edit::DocumentMut>() else {
        return Vec::new();
    };
    let servers = toml.get("mcp_servers").and_then(|s| s.as_table_like());
    servers
        .into_iter()
        .flat_map(|s| s.iter())
        .filter(|(name, entry)| {
            let part = |key: &str| entry.get(key).map(|v| v.to_string()).unwrap_or_default();
            opens(
                name,
                &format!("{} {} {}", part("command"), part("args"), part("url")),
            )
        })
        .map(|(name, _)| name.to_owned())
        .collect()
}

pub fn check(folder: &Path, connections: &[Connection]) -> Report {
    let mut reader = Reader {
        report: Report {
            folder: folder.to_owned(),
            branch: branch(folder),
            ..Report::default()
        },
        packages: Vec::new(),
        deployments: Vec::new(),
        known: BTreeSet::new(),
    };
    let walked: Result<Vec<Found>> = env_files::scan(folder, connections).and_then(|found| {
        env_files::walk(folder, |path, name| {
            let file = path.strip_prefix(folder).unwrap_or(path);
            let file = file.to_string_lossy().replace('\\', "/");
            reader.file(&file, name, path);
        })?;
        Ok(found)
    });
    match walked {
        Ok(found) => {
            reader.report.passwords = found;
            reader.finish()
        }
        Err(e) => Report {
            problem: Some(e.to_string()),
            ..reader.report
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_what_goes_around_dbguard() {
        let home = tempfile::TempDir::new().unwrap();
        let write = |name: &str, text: &str| {
            let path = home.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write(".git/HEAD", "ref: refs/heads/feature/a\n");
        write(
            ".env",
            "DATABASE_URL=postgres://u:hunter2@db.example.com/shop\n",
        );
        write(
            "package.json",
            r#"{"dependencies":{"next":"1","@prisma/client":"1"},"devDependencies":{"prisma":"1"},
               "scripts":{"build":"npm run db && next build","db":"prisma migrate deploy",
                          "reset":"prisma migrate reset","ci:db":"npx drizzle-kit push"}}"#,
        );
        write(
            ".github/workflows/deploy.yml",
            "# npx prisma db push\n- run: pnpm ci:db\n- run: npx supabase db push\n",
        );
        write("Dockerfile", r#"CMD ["npx", "prisma", "db", "push"]"#);
        write(
            "docker-compose.yml",
            "services:\n  db:\n    image: postgres:18\n",
        );
        write(
            ".mcp.json",
            r#"{"mcpServers":{"pg":{"command":"npx","args":["server-postgres"]},
                "dbguard":{"command":"/x/dbguard-mcp"},"docs":{"command":"docs"}}}"#,
        );
        write(
            "node_modules/a/package.json",
            r#"{"scripts":{"build":"prisma db push"}}"#,
        );
        let report = check(home.path(), &[]);
        assert_eq!(report.branch.as_deref(), Some("feature/a"));
        assert_eq!(report.frameworks, ["Next.js"]);
        assert_eq!(report.orms, ["Prisma"]);
        assert_eq!(report.docker, ["postgres:18"]);
        assert_eq!(report.servers.len(), 1);
        assert_eq!(report.passwords.len(), 1);
        let mut found: Vec<_> = report
            .automatic
            .iter()
            .map(|a| (a.file.as_str(), a.command.as_str()))
            .collect();
        found.sort_unstable();
        assert_eq!(
            found,
            [
                (".github/workflows/deploy.yml", "supabase db push"),
                (
                    ".github/workflows/deploy.yml, script ci:db",
                    "drizzle-kit push"
                ),
                ("Dockerfile", "prisma db push"),
                ("package.json, script build", "prisma migrate deploy"),
            ]
        );
        assert!(!serde_json::to_string(&report).unwrap().contains("hunter2"));
        assert!(check(&home.path().join("none"), &[]).problem.is_some());
    }

    #[test]
    fn reads_codex_servers() {
        let text = "[mcp_servers.db]\ncommand = \"npx\"\nargs = [\"mcp-mongodb\"]\n\
                    [mcp_servers.dbguard]\ncommand = \"dbguard-mcp\"\n";
        assert_eq!(database_servers(text), ["db"]);
        let opencode = r#"{"mcp":{"mysql":{"command":["npx","mysql-mcp"]},
            "servers":{"pg":{"command":["npx","server-postgres"]},"x":{"command":["y"]}}}}"#;
        assert_eq!(database_servers(opencode), ["mysql", "pg"]);
    }
}
