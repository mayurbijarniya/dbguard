//! The small program AI agents start. It holds no passwords, cannot reach a
//! database, and only passes requests to the DBGuard app.
//!
//! Standard output carries the MCP protocol, so nothing may print to it.

use dbguard_core::agent::{Request, ask};
use rmcp::{
    RoleServer, ServerHandler, ServiceExt,
    handler::server::wrapper::Parameters,
    model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig},
    schemars,
    service::RequestContext,
    tool, tool_handler, tool_router,
};

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct GetSchema {
    /// Database name from list_databases.
    database: String,
    /// Only these tables: exact names, or patterns such as order*. Leave it out to see everything.
    /// A large database then answers with a list of its tables only.
    #[serde(default)]
    tables: Vec<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct ProposeChange {
    /// Database name from list_databases.
    database: String,
    /// One SQL statement on one table: INSERT, UPDATE, DELETE or SELECT. Or a script that
    /// changes the structure, such as CREATE TABLE, ALTER TABLE or CREATE INDEX, with a
    /// semicolon after each statement. For a MongoDB
    /// database, one JSON object instead, such as
    /// {"collection": "customers", "operation": "deleteMany", "filter": {"active": false}}.
    /// Its operations are find, insertOne, insertMany, updateOne, updateMany, deleteOne and
    /// deleteMany, with "filter", "update", "document", "documents" or "sort".
    statement: String,
    /// Why this change is needed, in one plain sentence. The user reads this.
    reason: String,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct ProposeMigration {
    /// Database name from list_databases.
    database: String,
    /// Full path of the project, or of the folder that holds its migration files.
    project_folder: String,
    /// What the migrations are for, in one plain sentence. The user reads this.
    reason: String,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct GetChangeStatus {
    /// The change_id returned by propose_change.
    change_id: String,
    /// How long to wait for the user's decision, from 0 to 50 seconds.
    #[serde(default)]
    wait_seconds: u64,
}

struct DbGuard;

async fn send(request: Request) -> CallToolResult {
    match ask(&request).await {
        Ok(value) => CallToolResult::success(vec![ContentBlock::text(value.to_string())]),
        Err(e) => CallToolResult::error(vec![ContentBlock::text(e.to_string())]),
    }
}

fn agent_name(context: &RequestContext<RoleServer>) -> String {
    context
        .client_info()
        .map_or_else(|| "Unknown agent".to_owned(), |c| c.title.unwrap_or(c.name))
}

#[tool_router]
impl DbGuard {
    #[tool(
        description = "List the databases the user added to DBGuard, by name. \
        Call this first: the other tools need one of these names. It also says what each one is \
        for, such as production, which tables are closed to you, and the most rows one change may \
        touch.",
        annotations(
            title = "List databases",
            read_only_hint = true,
            open_world_hint = false
        )
    )]
    async fn list_databases(&self) -> CallToolResult {
        send(Request::ListDatabases).await
    }

    #[tool(
        description = "Get the tables, columns, primary keys and links between tables in one \
        database. It returns no row data. Some columns can be private: a SELECT that names one is blocked, so name the others. Call it before writing SQL. \
        A large database first gives only the names of its tables: call it again with the `tables` you need.",
        annotations(
            title = "Read the structure",
            read_only_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_schema(&self, Parameters(p): Parameters<GetSchema>) -> CallToolResult {
        send(Request::GetSchema {
            database: p.database,
            tables: p.tables,
        })
        .await
    }

    #[tool(
        description = "Send one SQL statement (or one MongoDB request) to DBGuard. INSERT, UPDATE \
        and DELETE run on a temporary copy first, and the user sees the real effect. The real \
        database changes only if the user approves in the DBGuard app; you cannot approve. Returns \
        a change_id: follow up with get_change_status, which is also how to follow a slow preview. \
        A SELECT or find returns up to 100 rows straight away, if the user allows reading, with private \
        values hidden; do not try to find them out another way. Joins \
        and RETURNING are blocked. Structure changes work if the user allows them. Send changes \
        of rows one by one, because the user then sees every row.",
        annotations(
            title = "Propose a change",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn propose_change(
        &self,
        Parameters(p): Parameters<ProposeChange>,
        context: RequestContext<RoleServer>,
    ) -> CallToolResult {
        send(Request::ProposeChange {
            database: p.database,
            statement: p.statement,
            reason: p.reason,
            agent: agent_name(&context),
        })
        .await
    }

    #[tool(
        description = "Send the Prisma, Drizzle or Supabase migration files of a project that the \
        database does not have yet. Use this instead of running prisma migrate, drizzle-kit \
        migrate or supabase db push. DBGuard reads the files itself, tries them on a copy, and \
        shows the user what is added, changed and lost. After approval it also records them as \
        done, so a later deploy does not run them again. Create the files first, for example with \
        prisma migrate dev on a local database or drizzle-kit generate. Returns a change_id.",
        annotations(
            title = "Propose migrations",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn propose_migration(
        &self,
        Parameters(p): Parameters<ProposeMigration>,
        context: RequestContext<RoleServer>,
    ) -> CallToolResult {
        send(Request::ProposeMigration {
            database: p.database,
            folder: p.project_folder.into(),
            reason: p.reason,
            agent: agent_name(&context),
        })
        .await
    }

    #[tool(
        description = "Check whether the user approved or rejected a change, and whether it was \
        saved. Set wait_seconds to wait for a decision instead of asking repeatedly. Only the \
        status APPLIED means the real database changed.",
        annotations(
            title = "Check a change",
            read_only_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_change_status(
        &self,
        Parameters(p): Parameters<GetChangeStatus>,
    ) -> CallToolResult {
        send(Request::GetChangeStatus {
            change_id: p.change_id,
            wait_seconds: p.wait_seconds,
        })
        .await
    }
}

#[tool_handler]
impl ServerHandler for DbGuard {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("dbguard", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "Use DBGuard for all database work. Never connect to a database yourself and never \
                 edit a database file. Never run a migration command such as prisma migrate deploy, \
                 prisma db push or drizzle-kit push against it. Steps: list_databases, get_schema, \
                 propose_change (or propose_migration for migration files), then \
                 get_change_status with wait_seconds 50 until the user decides. DBGuard runs each \
                 change on a copy and shows the user its real effect. Only the user can approve, in \
                 the DBGuard app: tell them that a change is waiting. If a change is blocked, read \
                 why and send a simpler statement. If DBGuard is not running, ask the user to open \
                 it, and do not go around it.",
            )
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    DbGuard
        .serve(rmcp::transport::stdio())
        .await?
        .waiting()
        .await?;
    Ok(())
}
