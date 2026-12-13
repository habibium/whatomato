use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

pub const DEFAULT_SERVER: &str = "https://whatomato.habibium.com";

#[derive(Debug, Parser)]
#[command(
    name = "whatomato",
    version,
    about = "Send and read WhatsApp through your Whatomato account",
    subcommand_required = true,
    arg_required_else_help = true
)]
pub struct Cli {
    /// The Whatomato server. When you have signed in, that server is used unless you set this.
    #[arg(long, global = true, env = "WHATOMATO_SERVER", value_name = "URL")]
    pub server: Option<String>,

    /// An access key, instead of a saved sign-in. It is not refreshed.
    #[arg(
        long,
        global = true,
        env = "WHATOMATO_TOKEN",
        value_name = "TOKEN",
        hide_env_values = true
    )]
    pub token: Option<String>,

    /// Print the answer as JSON. This is also what a pipe receives.
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Sign in. Prints a link and a code, and waits until you allow it in the browser.
    Login,
    /// Revoke this sign-in on the server and forget it here.
    Logout,
    /// Show what this sign-in may do.
    Whoami,
    #[command(subcommand)]
    Chats(Chats),
    #[command(subcommand)]
    Messages(Messages),
    /// Send a message.
    Send(SendArgs),
    /// React to a message. An empty emoji takes the reaction back.
    React(ReactArgs),
    #[command(subcommand)]
    Schedule(Schedule),
    #[command(subcommand)]
    Approvals(Approvals),
    #[command(subcommand)]
    Templates(Templates),
    #[command(subcommand)]
    Deliveries(Deliveries),
    #[command(subcommand)]
    Attachment(AttachmentCmd),
    #[command(subcommand)]
    Skill(SkillCmd),
}

#[derive(Debug, Subcommand)]
pub enum Chats {
    /// List chats this sign-in may read, the latest message first.
    List(PageArgs),
    /// Find a contact or group by part of a name.
    Find {
        /// Part of a name, at least 2 characters.
        query: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum Messages {
    /// Read one chat, the latest messages first.
    Read(ReadArgs),
    /// Wait for the next message in one chat.
    Wait(WaitArgs),
    /// Search message text.
    Search(SearchArgs),
}

#[derive(Debug, Subcommand)]
pub enum Schedule {
    /// Schedule a message once, or on a repeat.
    Add(ScheduleAdd),
    /// List scheduled messages.
    List(PageArgs),
    /// Change a scheduled message. Give only what changes.
    Update(ScheduleUpdate),
    /// Delete a scheduled message. What it already sent stays in the history.
    Delete {
        /// The schedule's id.
        id: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum Approvals {
    /// List requests that needed approval, the newest first.
    List(PageArgs),
    /// Show where one request stands.
    Get {
        /// The approval's id.
        id: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum Templates {
    /// List saved message templates.
    List(PageArgs),
}

#[derive(Debug, Subcommand)]
pub enum Deliveries {
    /// List recent sends, the newest first.
    List(PageArgs),
}

#[derive(Debug, Subcommand)]
pub enum AttachmentCmd {
    /// Save a picture or file from a message.
    Get(AttachmentGet),
}

#[derive(Debug, Subcommand)]
pub enum SkillCmd {
    /// Copy the agent skill into a directory an agent reads.
    Install(SkillInstall),
}

#[derive(Debug, clap::Args)]
pub struct PageArgs {
    /// How many to return, from 1 to 50. 20 when left out.
    #[arg(long)]
    pub limit: Option<u32>,
    /// How many to skip. Use the `next_offset` of the page before.
    #[arg(long)]
    pub offset: Option<u32>,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum ChatKind {
    Contact,
    Group,
}

impl ChatKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Contact => "contact",
            Self::Group => "group",
        }
    }
}

#[derive(Debug, clap::Args)]
pub struct SendArgs {
    /// `contact` for a person, `group` for a group.
    #[arg(long = "type", value_enum)]
    pub kind: ChatKind,
    /// A phone number with its country code, or a group's id.
    #[arg(long)]
    pub recipient: String,
    /// The message, or the caption of an attachment.
    #[arg(long)]
    pub body: Option<String>,
    /// The time zone variables such as {{date}} read in, such as Asia/Dhaka.
    #[arg(long)]
    pub timezone: Option<String>,
    /// The id of a message in this chat to quote.
    #[arg(long)]
    pub reply_to: Option<String>,
    /// A phone number to tag in a group. Repeat for each person.
    #[arg(long = "mention")]
    pub mentions: Vec<String>,
    /// A picture or file to send, up to 16 MB.
    #[arg(long)]
    pub attachment: Option<PathBuf>,
    /// An https address to send as the file, instead of `--attachment`.
    #[arg(long)]
    pub attachment_url: Option<String>,
    /// The name the file shows. Taken from the path when left out.
    #[arg(long)]
    pub file_name: Option<String>,
    /// A type such as image/jpeg. Taken from the file name when left out.
    #[arg(long)]
    pub mime_type: Option<String>,
}

#[derive(Debug, clap::Args)]
pub struct ReactArgs {
    #[arg(long = "type", value_enum)]
    pub kind: ChatKind,
    #[arg(long)]
    pub recipient: String,
    /// The message's id from `messages read` or `messages search`.
    #[arg(long)]
    pub message_id: String,
    /// One emoji. Empty takes the reaction back.
    #[arg(long)]
    pub emoji: String,
}

#[derive(Debug, clap::Args)]
pub struct ReadArgs {
    #[arg(long = "type", value_enum)]
    pub kind: ChatKind,
    #[arg(long)]
    pub recipient: String,
    /// The `next_before` of the page before, to go further back.
    #[arg(long)]
    pub before: Option<String>,
    /// How many messages, from 1 to 50. 20 when left out.
    #[arg(long)]
    pub limit: Option<u32>,
}

#[derive(Debug, clap::Args)]
pub struct WaitArgs {
    #[arg(long = "type", value_enum)]
    pub kind: ChatKind,
    #[arg(long)]
    pub recipient: String,
    /// A message id from `messages read` or an earlier wait. Pass it so none is missed between calls.
    #[arg(long)]
    pub after: Option<String>,
    /// How long to wait, in seconds. 25 when left out, and at most 50.
    #[arg(long)]
    pub timeout: Option<u32>,
    /// Also return your own messages. Without this, only other people's are returned.
    #[arg(long)]
    pub include_own: bool,
}

#[derive(Debug, clap::Args)]
pub struct SearchArgs {
    /// Part of a message, at least 2 characters.
    pub query: String,
    /// With `--recipient`, search only that chat.
    #[arg(long = "type", value_enum)]
    pub kind: Option<ChatKind>,
    #[arg(long)]
    pub recipient: Option<String>,
}

#[derive(Debug, clap::Args)]
pub struct ScheduleAdd {
    #[arg(long = "type", value_enum)]
    pub kind: ChatKind,
    #[arg(long)]
    pub recipient: String,
    #[arg(long)]
    pub body: String,
    /// Send once, at this time. An RFC 3339 date and time, in the future.
    #[arg(long)]
    pub at: Option<String>,
    /// Repeat on this cron expression: minute hour day month weekday.
    #[arg(long)]
    pub cron: Option<String>,
    /// Repeat at sunrise. Use with `--timezone`.
    #[arg(long)]
    pub sunrise: bool,
    /// Repeat at sunset. Use with `--timezone`.
    #[arg(long)]
    pub sunset: bool,
    /// Minutes after sunrise or sunset, or before when negative.
    #[arg(long, default_value_t = 0)]
    pub offset_minutes: i32,
    /// Cron's day fields for a sunrise or sunset: day month weekday. `* * *` is every day.
    #[arg(long, default_value = "* * *")]
    pub days: String,
    /// Where the sun is watched from, with `--longitude`. The time zone's main city when both are left out.
    #[arg(long)]
    pub latitude: Option<f64>,
    #[arg(long)]
    pub longitude: Option<f64>,
    /// The time zone a repeat reads in, such as Asia/Dhaka. UTC when left out.
    #[arg(long)]
    pub timezone: Option<String>,
    /// The template the text came from.
    #[arg(long)]
    pub template: Option<String>,
    /// Create it switched off.
    #[arg(long)]
    pub disabled: bool,
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, clap::Args)]
pub struct ScheduleUpdate {
    /// The schedule's id.
    pub id: String,
    #[arg(long = "type", value_enum)]
    pub kind: Option<ChatKind>,
    #[arg(long)]
    pub recipient: Option<String>,
    #[arg(long)]
    pub body: Option<String>,
    #[arg(long)]
    pub at: Option<String>,
    #[arg(long)]
    pub cron: Option<String>,
    #[arg(long)]
    pub sunrise: bool,
    #[arg(long)]
    pub sunset: bool,
    #[arg(long)]
    pub offset_minutes: Option<i32>,
    #[arg(long)]
    pub days: Option<String>,
    #[arg(long)]
    pub latitude: Option<f64>,
    #[arg(long)]
    pub longitude: Option<f64>,
    #[arg(long)]
    pub timezone: Option<String>,
    #[arg(long)]
    pub template: Option<String>,
    /// Switch it on.
    #[arg(long)]
    pub enable: bool,
    /// Switch it off. This does not wait for approval.
    #[arg(long)]
    pub disable: bool,
}

#[derive(Debug, clap::Args)]
pub struct AttachmentGet {
    #[arg(long = "type", value_enum)]
    pub kind: ChatKind,
    #[arg(long)]
    pub recipient: String,
    #[arg(long)]
    pub message_id: String,
    /// Where to write the file. The name it came with, in the current directory, when left out.
    #[arg(long)]
    pub out: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum SkillTarget {
    /// `.agents/skills`, which Codex, `OpenCode` and Antigravity read.
    Agents,
    /// Claude Code, as a plugin under `.claude/skills`.
    Claude,
    /// Antigravity's own global directory, `~/.gemini/config/skills`, when `--global` is set.
    Antigravity,
}

#[derive(Debug, clap::Args)]
pub struct SkillInstall {
    /// Write under the home directory. Without this, write in the current directory.
    #[arg(long)]
    pub global: bool,
    /// Which agent to write for. Repeat to write for more than one. `agents` when left out.
    #[arg(long = "for", value_enum)]
    pub targets: Vec<SkillTarget>,
}

impl Cli {
    #[cfg(test)]
    pub fn parse_from<I, T>(args: I) -> Result<Self, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<std::ffi::OsString> + Clone,
    {
        Self::try_parse_from(args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_reads_the_server_and_json_is_global() {
        let cli = Cli::parse_from([
            "whatomato",
            "--json",
            "login",
            "--server",
            "http://localhost:5173",
        ])
        .unwrap();
        assert!(cli.json);
        assert_eq!(cli.server.as_deref(), Some("http://localhost:5173"));
        assert!(matches!(cli.command, Command::Login));
    }

    #[test]
    fn an_access_key_is_a_flag_and_send_takes_a_recipient() {
        let cli = Cli::parse_from([
            "whatomato",
            "--token",
            "whatomato_ak_test",
            "send",
            "--type",
            "contact",
            "--recipient",
            "+8801711111111",
            "--body",
            "Hello",
        ])
        .unwrap();
        assert_eq!(cli.token.as_deref(), Some("whatomato_ak_test"));
        let Command::Send(send) = cli.command else {
            panic!("send");
        };
        assert_eq!(send.recipient, "+8801711111111");
        assert_eq!(send.body.as_deref(), Some("Hello"));
    }

    #[test]
    fn a_missing_command_is_a_usage_error() {
        let error = Cli::parse_from(["whatomato"]).unwrap_err();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
        );
    }
}
