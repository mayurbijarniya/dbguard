//! Copies made by an online service. Neon and PlanetScale can branch a whole
//! database, so nothing is downloaded. Every branch must be deleted again: it
//! holds real data and can cost money.

use std::time::Duration;

use dbguard_core::{Error, Result, engine::now, model::ChangeSet};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use tokio::sync::OnceCell;
use uuid::Uuid;

/// Where the services' APIs are. Tests point these at their own server.
#[derive(Clone)]
pub struct Apis {
    pub neon: String,
    pub planetscale: String,
}

impl Default for Apis {
    fn default() -> Self {
        Self {
            neon: "https://console.neon.tech/api/v2".into(),
            planetscale: "https://api.planetscale.com/v1".into(),
        }
    }
}

struct Api {
    service: &'static str,
    base: String,
    /// The whole `Authorization` header. Never shown or logged.
    key: String,
}

fn blocked<T>(message: impl Into<String>) -> Result<T> {
    Err(Error::Blocked(message.into()))
}

/// Only letters, digits, `-` and `_`, so a name cannot change the address.
fn safe<'a>(name: &'a str, what: &str) -> Result<&'a str> {
    let fine = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    if name.is_empty() || !name.chars().all(fine) {
        return blocked(format!("The {what} is not valid."));
    }
    Ok(name)
}

impl Api {
    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value> {
        let service = self.service;
        let problem = |e: reqwest::Error| {
            Error::Blocked(format!("{service} did not answer: {}", e.without_url()))
        };
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("DBGuard")
            .build()
            .map_err(problem)?;
        let mut request = client
            .request(method, format!("{}{path}", self.base))
            .header("Authorization", &self.key);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let answer = request.send().await.map_err(problem)?;
        let status = answer.status();
        let text = answer.text().await.map_err(problem)?;
        let value: Value = serde_json::from_str(&text).unwrap_or_default();
        match status {
            s if s.is_success() => Ok(value),
            StatusCode::NOT_FOUND => Err(Error::NotFound(format!(
                "{service} could not find this. Check the project and the API key."
            ))),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                blocked(format!("{service} did not accept the API key."))
            }
            s => blocked(format!(
                "{service} refused ({}): {}",
                s.as_u16(),
                value["message"].as_str().unwrap_or("no reason given")
            )),
        }
    }

    async fn delete(&self, path: &str) -> Result<()> {
        match self.call(Method::DELETE, path, None).await {
            Ok(_) | Err(Error::NotFound(_)) => Ok(()),
            Err(e) => Err(e),
        }
    }
}

fn text(value: &Value, name: &str, service: &str) -> Result<String> {
    match value[name].as_str() {
        Some(text) if !text.is_empty() => Ok(text.to_owned()),
        _ => blocked(format!("{service} sent an answer without \"{name}\".")),
    }
}

fn new_key(key: Option<String>, service: &str) -> Result<String> {
    key.ok_or_else(|| {
        Error::Blocked(format!(
            "An API key for {service} is needed to make a preview copy."
        ))
    })
}

/// Adds what happened to the branch to the result of the preview.
pub fn report_removal(
    result: Result<ChangeSet>,
    removed: Result<()>,
    name: &str,
) -> Result<ChangeSet> {
    let Err(problem) = removed else { return result };
    let warning = format!(
        "The preview copy {name} could not be deleted: {problem} DBGuard tries again at its \
         next start. You can also delete it yourself."
    );
    match result {
        Ok(mut set) => {
            set.note = format!("{} {warning}", set.note).trim().to_owned();
            Ok(set)
        }
        Err(e) => blocked(format!("{e} {warning}")),
    }
}

/// Names start with the connection's id, so that DBGuard on another computer
/// never deletes a branch that is in use here.
fn prefix(connection: &str) -> String {
    let id: String = connection.chars().filter(|c| *c != '-').take(12).collect();
    format!("dbguard-preview-{id}-")
}

fn new_name(prefix: &str) -> String {
    let random = Uuid::new_v4().simple().to_string();
    format!("{prefix}{}", &random[..8])
}

/// A preview takes minutes. This is long enough to never be in the way.
const BRANCH_LIFE: i64 = 2 * 60 * 60 * 1000;

pub struct Neon {
    api: Api,
    /// Empty when the user did not give it. Then it is looked up by the host.
    given: String,
    host: String,
    project: OnceCell<String>,
    prefix: String,
}

pub struct NeonBranch {
    pub id: String,
    pub name: String,
    pub host: String,
    operations: Vec<String>,
}

impl Neon {
    pub fn new(
        apis: &Apis,
        project: &str,
        host: &str,
        key: Option<String>,
        connection: &str,
    ) -> Result<Self> {
        if !project.is_empty() {
            safe(project, "Neon project id")?;
        }
        Ok(Self {
            api: Api {
                service: "Neon",
                base: apis.neon.clone(),
                key: format!("Bearer {}", new_key(key, "Neon")?),
            },
            given: project.to_owned(),
            host: host.to_owned(),
            project: OnceCell::new(),
            prefix: prefix(connection),
        })
    }

    async fn project(&self) -> Result<&str> {
        let find = || async {
            if !self.given.is_empty() {
                return Ok(format!("/projects/{}", self.given));
            }
            for project in self.projects().await? {
                let project = &project;
                let id = text(project, "id", "Neon")?;
                let path = format!("/projects/{}", safe(&id, "project id")?);
                if self.endpoint(&path, &self.host).await?.is_some() {
                    return Ok(path);
                }
            }
            blocked(
                "Neon did not say which project this database is in. Copy the project id from \
                 Neon's project settings.",
            )
        };
        self.project.get_or_try_init(find).await.map(String::as_str)
    }

    /// Neon wants to know the organization for a personal key, and lists the
    /// projects of one at a time.
    async fn projects(&self) -> Result<Vec<Value>> {
        let path = "/projects?limit=100";
        let mut answers = Vec::new();
        match self.api.call(Method::GET, path, None).await {
            Err(Error::Blocked(why)) if why.contains("org_id") => {
                let own = "/users/me/organizations";
                let found = self.api.call(Method::GET, own, None).await?;
                for one in found["organizations"].as_array().into_iter().flatten() {
                    let id = text(one, "id", "Neon")?;
                    let path = format!("{path}&org_id={}", safe(&id, "organization")?);
                    answers.push(self.api.call(Method::GET, &path, None).await?);
                }
            }
            answer => answers.push(answer?),
        }
        let lists = answers
            .iter_mut()
            .filter_map(|a| a["projects"].as_array_mut());
        Ok(lists.flat_map(std::mem::take).collect())
    }

    async fn endpoint(&self, project: &str, host: &str) -> Result<Option<Value>> {
        let path = format!("{project}/endpoints");
        let mut answer = self.api.call(Method::GET, &path, None).await?;
        let list = answer["endpoints"].as_array_mut();
        Ok(list.and_then(|list| {
            let place = list.iter().position(|e| e["host"].as_str() == Some(host))?;
            Some(list.swap_remove(place))
        }))
    }

    /// Finds the branch that `host` belongs to. The project's default branch
    /// may hold other data.
    pub async fn branch_of(&self, host: &str) -> Result<String> {
        match self.endpoint(self.project().await?, host).await? {
            Some(endpoint) => text(&endpoint, "branch_id", "Neon"),
            None => blocked("This Neon project has no database with this host."),
        }
    }

    pub async fn create(&self, parent: &str) -> Result<NeonBranch> {
        let name = new_name(&self.prefix);
        let mut body = json!({
            "branch": { "name": name, "parent_id": parent },
            "endpoints": [{ "type": "read_write" }],
        });
        let path = format!("{}/branches", self.project().await?);
        // Neon deletes the branch by itself if this computer never can. Not
        // every plan has this, so a refusal is followed by a plain request.
        let end = bson::DateTime::from_millis(now() + BRANCH_LIFE);
        if let Ok(end) = end.try_to_rfc3339_string() {
            body["branch"]["expires_at"] = end.into();
        }
        let answer = match self.api.call(Method::POST, &path, Some(body.clone())).await {
            Err(Error::Blocked(why)) if why.contains("expir") => {
                if let Some(branch) = body["branch"].as_object_mut() {
                    branch.remove("expires_at");
                }
                self.api.call(Method::POST, &path, Some(body)).await?
            }
            answer => answer?,
        };
        let id = text(&answer["branch"], "id", "Neon")?;
        let operations = answer["operations"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|o| o["id"].as_str().map(str::to_owned))
            .collect();
        match text(&answer["endpoints"][0], "host", "Neon") {
            Ok(host) => Ok(NeonBranch {
                id,
                name,
                host,
                operations,
            }),
            Err(e) => match self.delete(&id).await {
                Ok(()) => Err(e),
                Err(problem) => blocked(format!("{e} {name} could not be deleted: {problem}")),
            },
        }
    }

    pub async fn wait(&self, branch: &NeonBranch) -> Result<()> {
        for id in &branch.operations {
            let path = format!(
                "{}/operations/{}",
                self.project().await?,
                safe(id, "operation")?
            );
            let mut tries = 0;
            loop {
                let answer = self.api.call(Method::GET, &path, None).await?;
                match answer["operation"]["status"].as_str() {
                    Some("finished" | "skipped") => break,
                    Some("failed" | "error" | "cancelled") => {
                        return blocked("Neon could not make the preview branch.");
                    }
                    _ if tries == 120 => {
                        return blocked("Neon took too long to make the preview branch.");
                    }
                    _ => tokio::time::sleep(Duration::from_secs(1)).await,
                }
                tries += 1;
            }
        }
        Ok(())
    }

    pub async fn delete(&self, id: &str) -> Result<()> {
        let path = format!(
            "{}/branches/{}",
            self.project().await?,
            safe(id, "branch id")?
        );
        self.api.delete(&path).await
    }

    pub async fn remove_leftovers(&self) -> Result<()> {
        let path = format!("{}/branches?search={}", self.project().await?, self.prefix);
        let answer = self.api.call(Method::GET, &path, None).await?;
        for branch in answer["branches"].as_array().into_iter().flatten() {
            if branch["name"]
                .as_str()
                .is_some_and(|n| n.starts_with(&self.prefix))
            {
                self.delete(&text(branch, "id", "Neon")?).await?;
            }
        }
        Ok(())
    }
}

pub struct PlanetScale {
    api: Api,
    branches: String,
    parent: String,
    prefix: String,
}

pub struct Access {
    pub host: String,
    pub user: String,
    pub password: String,
}

impl PlanetScale {
    /// `project` is `organization/branch`. `key` is `ID:TOKEN` of a service token.
    pub fn new(
        apis: &Apis,
        project: &str,
        database: &str,
        key: Option<String>,
        connection: &str,
    ) -> Result<Self> {
        let (organization, parent) = project.split_once('/').unwrap_or((project, "main"));
        Ok(Self {
            api: Api {
                service: "PlanetScale",
                base: apis.planetscale.clone(),
                key: new_key(key, "PlanetScale")?,
            },
            branches: format!(
                "/organizations/{}/databases/{}/branches",
                safe(organization, "PlanetScale organization")?,
                safe(database, "PlanetScale database")?
            ),
            parent: safe(parent, "PlanetScale branch")?.to_owned(),
            prefix: prefix(connection),
        })
    }

    /// When the newest backup was made. The preview shows data from then.
    pub async fn backup_time(&self) -> Result<String> {
        let path = format!("{}/{}/backups?per_page=25", self.branches, self.parent);
        let answer = self.api.call(Method::GET, &path, None).await?;
        let newest = answer["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|b| b["state"].as_str() == Some("success"))
            .filter_map(|b| b["completed_at"].as_str())
            .max();
        match newest {
            Some(time) => Ok(time.to_owned()),
            None => blocked("PlanetScale has no finished backup to copy yet."),
        }
    }

    pub async fn create(&self) -> Result<String> {
        let name = new_name(&self.prefix);
        let body = json!({
            "name": name,
            "parent_branch": self.parent,
            "seed_data": "last_successful_backup",
        });
        self.api
            .call(Method::POST, &self.branches, Some(body))
            .await?;
        Ok(name)
    }

    /// Waits for the data, then makes a password that stops working by itself.
    pub async fn open(&self, name: &str) -> Result<Access> {
        let path = format!("{}/{name}", self.branches);
        let mut tries = 0;
        while self.api.call(Method::GET, &path, None).await?["ready"] != true {
            if tries == 180 {
                return blocked("PlanetScale took too long to copy the data.");
            }
            tries += 1;
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
        let body = json!({ "name": "dbguard", "role": "readwriter", "ttl": 3600 });
        let path = format!("{path}/passwords");
        let answer = self.api.call(Method::POST, &path, Some(body)).await?;
        Ok(Access {
            host: text(&answer, "access_host_url", "PlanetScale")?,
            user: text(&answer, "username", "PlanetScale")?,
            password: text(&answer, "plain_text", "PlanetScale")?,
        })
    }

    pub async fn delete(&self, name: &str) -> Result<()> {
        let path = format!("{}/{}", self.branches, safe(name, "branch name")?);
        self.api.delete(&path).await
    }

    pub async fn remove_leftovers(&self) -> Result<()> {
        let path = format!("{}?q={}&per_page=100", self.branches, self.prefix);
        let answer = self.api.call(Method::GET, &path, None).await?;
        for branch in answer["data"].as_array().into_iter().flatten() {
            if let Some(name) = branch["name"].as_str()
                && name.starts_with(&self.prefix)
            {
                self.delete(name).await?;
            }
        }
        Ok(())
    }
}
