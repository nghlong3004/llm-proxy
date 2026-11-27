//! Resource/action CLI parsing and presentation, with hidden legacy account shortcuts.
mod status;
mod usage;
use crate::{
    accounts::{AccountStatus, now},
    adapters::outbound::claude_web::MAX_SESSION_BYTES,
    application::account_commands,
    bootstrap,
    config::{CLAUDE_WEB_PROVIDER, PROVIDERS},
    domain::account::AccountSelector,
};
use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Parser, Subcommand, ValueEnum};
use std::{
    io::{IsTerminal, Read},
    path::PathBuf,
};

#[derive(Parser)]
#[command(
    version,
    about = "Local coding-agent proxy for Codex, Antigravity and Claude Web"
)]
struct Cli {
    /// Private state/config directory; defaults to $XDG_STATE_HOME/llm-proxy.
    #[arg(long, global = true, env = "LLM_PROXY_STATE_DIR", value_name = "PATH")]
    state_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    /// Xem trạng thái account.
    #[command(hide = true)]
    Status(StatusArgs),
    /// Legacy shortcut for accounts add.
    #[command(hide = true)]
    Login(AddArgs),
    /// Legacy shortcut for accounts reset-quota.
    #[command(hide = true)]
    ResetQuota(ResetQuotaArgs),
    /// Sign in and manage subscription accounts.
    Accounts {
        #[command(subcommand)]
        command: AccountsCommand,
    },
    /// Change the provider for new requests on a running proxy.
    Use {
        #[arg(value_parser = clap::builder::PossibleValuesParser::new(PROVIDERS.iter().copied()))]
        provider: String,
    },
    /// Serve the client API; defaults to loopback only.
    Serve {
        /// Provider model used for unmapped client aliases; overrides config.toml.
        #[arg(long, value_name = "MODEL_ID")]
        default_model: Option<String>,
        /// Listening IP; use 0.0.0.0 inside a container, not on a public host.
        #[arg(long, value_name = "IP_ADDRESS")]
        listen_address: Option<std::net::IpAddr>,
        /// Local API listening port; overrides config.toml.
        #[arg(long, value_name = "PORT")]
        listen_port: Option<u16>,
    },
}
#[derive(Subcommand)]
enum AccountsCommand {
    /// Add or renew a Codex, Antigravity (agy) or Claude Web account.
    Add(AddArgs),
    /// Xem trạng thái, quota và lịch reset của account.
    Status(StatusArgs),
    /// Preview or redeem a BANKED reset; does not buy prepaid credits.
    ResetQuota(ResetQuotaArgs),
    /// Legacy Codex login; use accounts add codex instead.
    #[command(hide = true)]
    Login {
        #[arg(long, value_name = "ACCOUNT_NAME")]
        name: String,
        #[arg(long, value_enum, default_value = "browser", value_name = "METHOD")]
        login_method: LoginMethod,
    },
    /// Legacy account listing; use accounts status for usage information.
    #[command(hide = true)]
    List {
        #[arg(long, value_enum, default_value = "table", value_name = "FORMAT")]
        output_format: OutputFormat,
    },
    /// Remove an account by name. UUIDs and unique ID prefixes also work.
    Remove(AccountTarget),
    /// Change an account's display name.
    Rename {
        #[command(flatten)]
        target: AccountTarget,
        #[arg(value_name = "NEW_NAME")]
        new_name: String,
    },
    /// Prefer an account for new requests to its provider.
    Use(AccountTarget),
}

#[derive(Args)]
struct AccountTarget {
    #[arg(value_name = "NAME")]
    value: String,
    /// Match by full UUID or a unique ID prefix of at least 8 characters.
    #[arg(long, conflicts_with = "name")]
    id: bool,
    /// Match only the exact name, even if it also matches an ID or ID prefix.
    #[arg(long)]
    name: bool,
}

impl AccountTarget {
    fn selector(self) -> AccountSelector {
        if self.id {
            AccountSelector::Id(self.value)
        } else if self.name {
            AccountSelector::Name(self.value)
        } else {
            AccountSelector::NameOrId(self.value)
        }
    }
}
#[derive(Args)]
struct StatusArgs {
    /// Lọc theo tên provider. Bỏ qua để xem tất cả account.
    provider: Option<String>,
    /// Lấy dữ liệu mới từ provider thay vì chỉ đọc cache.
    #[arg(long)]
    refresh: bool,
    /// Hiển thị dạng bảng hoặc JSON.
    #[arg(long, value_enum, default_value = "table", value_name = "FORMAT")]
    output_format: OutputFormat,
}
#[derive(Args)]
struct AddArgs {
    #[arg(value_parser = login_provider)]
    provider: String,
    #[arg(long, value_name = "ACCOUNT_NAME")]
    name: String,
    /// OAuth method for Codex or AGY. Claude Web reads a sessionKey from stdin.
    #[arg(long, value_enum, value_name = "METHOD")]
    login_method: Option<LoginMethod>,
    /// Select a Claude Web organization UUID. The default chat organization has the most capabilities.
    #[arg(long, value_name = "UUID")]
    organization: Option<uuid::Uuid>,
}
#[derive(Args)]
struct ResetQuotaArgs {
    provider: String,
    #[arg(value_name = "ACCOUNT_ID", value_parser = account_id)]
    id: String,
    /// Confirm consuming a banked reset; without this flag, only preview.
    #[arg(long)]
    yes: bool,
    /// Explicitly reuse a prior request ID; never automatically retries a mutation.
    #[arg(long, value_name = "REQUEST_ID")]
    retry: Option<String>,
}
#[derive(Clone, Copy, ValueEnum)]
enum LoginMethod {
    Browser,
    DeviceCode,
}
#[derive(Clone, Copy, ValueEnum)]
enum OutputFormat {
    Table,
    Json,
}

fn login_provider(value: &str) -> std::result::Result<String, String> {
    if matches!(value, "codex" | "agy" | CLAUDE_WEB_PROVIDER) {
        Ok(value.to_owned())
    } else {
        Err("Unsupported login provider; available: codex, agy, claude-web".into())
    }
}

fn read_session() -> Result<String> {
    let stdin = std::io::stdin();
    ensure!(
        !stdin.is_terminal(),
        "Pipe the Claude Web sessionKey to stdin"
    );
    let mut session = String::new();
    // Allow the cookie name and a trailing CRLF in addition to the session value.
    let limit = MAX_SESSION_BYTES + "sessionKey=".len() + 2;
    stdin
        .lock()
        .take((limit + 1) as u64)
        .read_to_string(&mut session)
        .context("Cannot read Claude Web sessionKey from stdin")?;
    ensure!(
        session.len() <= limit,
        "Claude Web sessionKey exceeds size limit"
    );
    Ok(session)
}

fn account_id(value: &str) -> std::result::Result<String, String> {
    uuid::Uuid::parse_str(value)
        .map(|_| value.to_owned())
        .map_err(|_| "Invalid account ID; expected a UUID".into())
}

impl From<LoginMethod> for bootstrap::LoginMethod {
    fn from(method: LoginMethod) -> Self {
        match method {
            LoginMethod::Browser => Self::Browser,
            LoginMethod::DeviceCode => Self::DeviceCode,
        }
    }
}

pub async fn run() -> Result<()> {
    let cli = Cli::parse();
    let store = bootstrap::open_store(cli.state_dir.clone());
    match cli.command {
        Command::Status(StatusArgs {
            provider,
            refresh,
            output_format,
        })
        | Command::Accounts {
            command:
                AccountsCommand::Status(StatusArgs {
                    provider,
                    refresh,
                    output_format,
                }),
        } => {
            let report = bootstrap::account_status(store.await?, provider, refresh)
                .await
                .map_err(|error| match output_format {
                    OutputFormat::Table => anyhow::anyhow!(status::error_message(error)),
                    OutputFormat::Json => error.into(),
                })?;
            match output_format {
                OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&report)?),
                OutputFormat::Table => print!("{}", status::table(&report, refresh, now())),
            }
            if report.has_errors {
                match output_format {
                    OutputFormat::Table => {
                        bail!("Một số account có lỗi. Xem chi tiết trong kết quả.")
                    }
                    OutputFormat::Json => {
                        bail!("Account status includes errors; cached data is preserved above")
                    }
                }
            }
        }
        Command::Login(AddArgs {
            provider,
            name,
            login_method,
            organization,
        })
        | Command::Accounts {
            command:
                AccountsCommand::Add(AddArgs {
                    provider,
                    name,
                    login_method,
                    organization,
                }),
        } => {
            let store = store.await?;
            let account = if provider == CLAUDE_WEB_PROVIDER {
                ensure!(
                    login_method.is_none(),
                    "Claude Web reads a sessionKey from stdin without --login-method"
                );
                let session = tokio::task::spawn_blocking(read_session).await??;
                bootstrap::login_claude_web(store, name, session, organization).await?
            } else {
                ensure!(
                    organization.is_none(),
                    "--organization is only supported for Claude Web"
                );
                let method = login_method.unwrap_or(LoginMethod::Browser).into();
                bootstrap::login_provider(store, provider, name, method).await?
            };
            println!(
                "Signed in: {} ({})",
                usage::terminal(&account.name),
                usage::terminal(&account.id)
            );
        }
        Command::ResetQuota(ResetQuotaArgs {
            provider,
            id,
            yes,
            retry,
        })
        | Command::Accounts {
            command:
                AccountsCommand::ResetQuota(ResetQuotaArgs {
                    provider,
                    id,
                    yes,
                    retry,
                }),
        } => {
            if retry.is_some() {
                eprintln!(
                    "Explicit retry reuses the same request ID; provider idempotency retention is not guaranteed."
                );
            }
            let report = bootstrap::reset_quota(store.await?, provider, id, yes, retry).await?;
            print!("{}", usage::reset_table(&report));
            if report.error.is_some() || report.refresh_error.is_some() || report.outcome_unknown {
                bail!("Quota reset needs attention; see the outcome and request ID above");
            }
        }
        Command::Accounts {
            command: AccountsCommand::Login { name, login_method },
        } => {
            let account = bootstrap::login(store.await?, name, login_method.into()).await?;
            println!(
                "Signed in: {} ({})",
                usage::terminal(&account.name),
                usage::terminal(&account.id)
            );
        }
        Command::Accounts {
            command: AccountsCommand::List { output_format },
        } => {
            let registry = bootstrap::list_accounts(store.await?).await?;
            if matches!(output_format, OutputFormat::Json) {
                println!("{}", usage::legacy_json(&registry)?);
            } else if registry.accounts.is_empty() {
                println!("No accounts. Run: llm-proxy accounts add codex --name personal");
            } else {
                println!("  ACCOUNT ID                            NAME                  STATUS");
                for account in registry.accounts {
                    let active = if registry.active.get(&account.provider) == Some(&account.id) {
                        "*"
                    } else {
                        " "
                    };
                    let status = match account.status {
                        AccountStatus::Available => "available".into(),
                        AccountStatus::NeedsLogin => "sign in again".into(),
                        AccountStatus::QuotaExhausted { reset_at } if reset_at <= now() => {
                            "quota reset; available next request".into()
                        }
                        AccountStatus::QuotaExhausted { reset_at } => format!(
                            "quota exhausted; retry in {}s (Unix {reset_at})",
                            reset_at.saturating_sub(now())
                        ),
                    };
                    println!(
                        "{active} {}  {:<20}  {status}",
                        usage::terminal(&account.id),
                        usage::terminal(&account.name)
                    );
                }
            }
        }
        Command::Accounts {
            command: AccountsCommand::Remove(target),
        } => {
            account_commands::remove(store.await?, target.selector()).await?;
            println!("Account removed. Requests already sent may finish.");
        }
        Command::Accounts {
            command: AccountsCommand::Rename { target, new_name },
        } => {
            account_commands::rename(store.await?, target.selector(), new_name).await?;
            println!("Account renamed.");
        }
        Command::Accounts {
            command: AccountsCommand::Use(target),
        } => {
            account_commands::use_account(store.await?, target.selector()).await?;
            println!("Account preference saved.");
        }
        Command::Serve {
            default_model,
            listen_address,
            listen_port,
        } => {
            bootstrap::serve(store.await?, default_model, listen_address, listen_port).await?;
        }
        Command::Use { provider } => {
            let directory = cli
                .state_dir
                .map(Ok)
                .unwrap_or_else(crate::config::state_dir)?;
            bootstrap::use_provider(&directory, &provider).await?;
            println!("Provider for new requests: {provider}");
        }
    }
    Ok(())
}
