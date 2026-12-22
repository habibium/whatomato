use std::{
    fs,
    path::{Path, PathBuf},
};

use base64::Engine;
use serde_json::{Map, Value, json};

use crate::{
    api::{Piece, ToolReply},
    args::{AttachmentGet, Command, PageArgs, ScheduleAdd, ScheduleUpdate, SearchArgs},
    failure::Failure,
};

const FILE_MAX: u64 = 16 * 1024 * 1024;

#[derive(Debug)]
pub enum Work<'a> {
    Login,
    Logout,
    Skill(&'a crate::args::SkillInstall),
    Tool {
        name: &'static str,
        arguments: Value,
    },
    Attachment(&'a AttachmentGet),
    Send(&'a crate::args::SendArgs),
}

pub fn work(command: &Command) -> Result<Work<'_>, Failure> {
    Ok(match command {
        Command::Login => Work::Login,
        Command::Logout => Work::Logout,
        Command::Skill(crate::args::SkillCmd::Install(install)) => Work::Skill(install),
        Command::Whoami => tool("whoami", Map::new()),
        Command::Chats(crate::args::Chats::List(page)) => tool("list_chats", page_args(page)),
        Command::Chats(crate::args::Chats::Find { query }) => {
            tool("find_chats", object([("query", Some(json!(query)))]))
        }
        Command::Messages(crate::args::Messages::Read(read)) => tool(
            "read_messages",
            object([
                ("recipient_type", Some(json!(read.kind.as_str()))),
                ("recipient", Some(json!(read.recipient))),
                ("before", read.before.as_deref().map(|text| json!(text))),
                ("limit", read.limit.map(|number| json!(number))),
            ]),
        ),
        Command::Messages(crate::args::Messages::Wait(wait)) => tool(
            "wait_for_message",
            object([
                ("recipient_type", Some(json!(wait.kind.as_str()))),
                ("recipient", Some(json!(wait.recipient))),
                ("after", wait.after.as_deref().map(|text| json!(text))),
                ("timeout_seconds", wait.timeout.map(|number| json!(number))),
                ("include_own", wait.include_own.then_some(json!(true))),
            ]),
        ),
        Command::Messages(crate::args::Messages::Search(search)) => {
            tool("search_messages", search_args(search)?)
        }
        Command::Send(send) => Work::Send(send),
        Command::React(react) => tool(
            "react_to_message",
            object([
                ("recipient_type", Some(json!(react.kind.as_str()))),
                ("recipient", Some(json!(react.recipient))),
                ("message_id", Some(json!(react.message_id))),
                ("emoji", Some(json!(react.emoji))),
            ]),
        ),
        Command::Schedule(crate::args::Schedule::Add(add)) => {
            tool("schedule_message", schedule_add(add)?)
        }
        Command::Schedule(crate::args::Schedule::List(page)) => {
            tool("list_scheduled_messages", page_args(page))
        }
        Command::Schedule(crate::args::Schedule::Update(update)) => {
            tool("update_scheduled_message", schedule_update(update)?)
        }
        Command::Schedule(crate::args::Schedule::Delete { id }) => tool(
            "delete_scheduled_message",
            object([("scheduled_message_id", Some(json!(id)))]),
        ),
        Command::Approvals(crate::args::Approvals::List(page)) => {
            tool("list_approvals", page_args(page))
        }
        Command::Approvals(crate::args::Approvals::Get { id }) => {
            tool("get_approval", object([("approval_id", Some(json!(id)))]))
        }
        Command::Templates(crate::args::Templates::List(page)) => {
            tool("list_templates", page_args(page))
        }
        Command::Deliveries(crate::args::Deliveries::List(page)) => {
            tool("list_deliveries", page_args(page))
        }
        Command::Attachment(crate::args::AttachmentCmd::Get(get)) => Work::Attachment(get),
    })
}

pub fn attachment_arguments(get: &AttachmentGet) -> Value {
    Value::Object(object([
        ("recipient_type", Some(json!(get.kind.as_str()))),
        ("recipient", Some(json!(get.recipient))),
        ("message_id", Some(json!(get.message_id))),
    ]))
}

pub fn write_attachment(
    get: &AttachmentGet,
    reply: &ToolReply,
) -> Result<std::path::PathBuf, Failure> {
    let file = reply.pieces.iter().rev().find_map(|piece| match piece {
        Piece::Bytes { mime, bytes } => Some((mime.clone(), bytes.clone())),
        Piece::Text(text) if reply.pieces.len() > 1 => Some((None, text.clone().into_bytes())),
        Piece::Text(_) => None,
    });
    let Some((mime, bytes)) = file else {
        return Err(Failure::Message(
            "The message has no file this command can save.".into(),
        ));
    };
    let path = get.out.clone().unwrap_or_else(|| {
        suggested_name(&reply.text).unwrap_or_else(|| PathBuf::from(fallback_name(mime.as_deref())))
    });
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(Failure::message)?;
    }
    fs::write(&path, bytes).map_err(Failure::message)?;
    Ok(path)
}

const fn tool(name: &'static str, arguments: Map<String, Value>) -> Work<'static> {
    Work::Tool {
        name,
        arguments: Value::Object(arguments),
    }
}

fn page_args(page: &PageArgs) -> Map<String, Value> {
    object([
        ("limit", page.limit.map(|number| json!(number))),
        ("offset", page.offset.map(|number| json!(number))),
    ])
}

fn search_args(search: &SearchArgs) -> Result<Map<String, Value>, Failure> {
    if search.kind.is_some() != search.recipient.is_some() {
        return Err(Failure::Usage(
            "Pass --type and --recipient together, or neither.".into(),
        ));
    }
    Ok(object([
        ("query", Some(json!(search.query))),
        (
            "recipient_type",
            search.kind.map(|kind| json!(kind.as_str())),
        ),
        (
            "recipient",
            search.recipient.as_deref().map(|text| json!(text)),
        ),
    ]))
}

pub fn send_args(send: &crate::args::SendArgs) -> Result<Map<String, Value>, Failure> {
    if send.attachment.is_some() && send.attachment_url.is_some() {
        return Err(Failure::Usage(
            "Pass --attachment or --attachment-url, not both.".into(),
        ));
    }
    let mut arguments = object([
        ("recipient_type", Some(json!(send.kind.as_str()))),
        ("recipient", Some(json!(send.recipient))),
        ("body", send.body.as_deref().map(|text| json!(text))),
        ("timezone", send.timezone.as_deref().map(|text| json!(text))),
        ("reply_to", send.reply_to.as_deref().map(|text| json!(text))),
    ]);
    if !send.mentions.is_empty() {
        arguments.insert("mentions".into(), json!(send.mentions));
    }
    if let Some(url) = &send.attachment_url {
        arguments.insert(
            "attachment".into(),
            Value::Object(object([
                ("url", Some(json!(url))),
                (
                    "file_name",
                    send.file_name.as_deref().map(|text| json!(text)),
                ),
                (
                    "mime_type",
                    send.mime_type.as_deref().map(|text| json!(text)),
                ),
            ])),
        );
    }
    Ok(arguments)
}

pub fn file_attachment(
    path: &Path,
    send: &crate::args::SendArgs,
) -> Result<Map<String, Value>, Failure> {
    let length = fs::metadata(path).map_err(Failure::message)?.len();
    if length > FILE_MAX {
        return Err(Failure::Usage(
            "The attachment is larger than 16 MB.".into(),
        ));
    }
    let bytes = fs::read(path).map_err(Failure::message)?;
    let name = send.file_name.clone().or_else(|| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
    });
    Ok(object([
        (
            "data",
            Some(json!(
                base64::engine::general_purpose::STANDARD.encode(bytes)
            )),
        ),
        ("file_name", name.as_deref().map(|text| json!(text))),
        (
            "mime_type",
            send.mime_type.as_deref().map(|text| json!(text)),
        ),
    ]))
}

/// A file's length and the name it goes under
pub fn file_meta(path: &Path, send: &crate::args::SendArgs) -> Result<(u64, String), Failure> {
    let file = fs::metadata(path)
        .map_err(|error| Failure::Message(format!("Couldn't open {}: {error}.", path.display())))?;
    if !file.is_file() {
        return Err(Failure::Usage(format!("{} isn't a file.", path.display())));
    }
    let length = file.len();
    if length == 0 {
        return Err(Failure::Usage("The attachment is empty.".into()));
    }
    let name = send.file_name.clone().unwrap_or_else(|| {
        path.file_name().map_or_else(
            || "file".to_owned(),
            |name| name.to_string_lossy().into_owned(),
        )
    });
    Ok((length, name))
}

fn schedule_add(add: &ScheduleAdd) -> Result<Map<String, Value>, Failure> {
    let once = add.at.is_some();
    let cron = add.cron.is_some();
    let sun = add.sunrise || add.sunset;
    if usize::from(once) + usize::from(cron) + usize::from(sun) != 1 || (add.sunrise && add.sunset)
    {
        return Err(Failure::Usage(
            "Give one of --at, --cron, --sunrise or --sunset.".into(),
        ));
    }
    let (kind, run_at, recurrence) = if let Some(at) = &add.at {
        ("once", Some(json!(at)), None)
    } else if let Some(expression) = &add.cron {
        (
            "recurring",
            None,
            Some(json!({"type": "cron", "expression": expression})),
        )
    } else {
        (
            "recurring",
            None,
            Some(sun_recurrence(
                add.sunrise,
                add.offset_minutes,
                &add.days,
                add.latitude,
                add.longitude,
            )?),
        )
    };
    Ok(object([
        ("recipient_type", Some(json!(add.kind.as_str()))),
        ("recipient", Some(json!(add.recipient))),
        ("body", Some(json!(add.body))),
        ("schedule_kind", Some(json!(kind))),
        ("run_at", run_at),
        ("recurrence", recurrence),
        ("timezone", add.timezone.as_deref().map(|text| json!(text))),
        (
            "template_id",
            add.template.as_deref().map(|text| json!(text)),
        ),
        (
            "enabled",
            if add.disabled {
                Some(json!(false))
            } else {
                None
            },
        ),
    ]))
}

fn schedule_update(update: &ScheduleUpdate) -> Result<Map<String, Value>, Failure> {
    if update.enable && update.disable {
        return Err(Failure::Usage(
            "Pass --enable or --disable, not both.".into(),
        ));
    }
    if update.sunrise && update.sunset {
        return Err(Failure::Usage(
            "Pass --sunrise or --sunset, not both.".into(),
        ));
    }
    if update.at.is_some() && (update.cron.is_some() || update.sunrise || update.sunset) {
        return Err(Failure::Usage("Pass --at, or a repeat, not both.".into()));
    }
    let recurrence = if let Some(expression) = &update.cron {
        Some(json!({"type": "cron", "expression": expression}))
    } else if update.sunrise || update.sunset {
        Some(sun_recurrence(
            update.sunrise,
            update.offset_minutes.unwrap_or(0),
            update.days.as_deref().unwrap_or("* * *"),
            update.latitude,
            update.longitude,
        )?)
    } else {
        None
    };
    let schedule_kind = if update.at.is_some() {
        Some(json!("once"))
    } else if recurrence.is_some() {
        Some(json!("recurring"))
    } else {
        None
    };
    let enabled = if update.enable {
        Some(json!(true))
    } else if update.disable {
        Some(json!(false))
    } else {
        None
    };
    Ok(object([
        ("scheduled_message_id", Some(json!(update.id))),
        (
            "recipient_type",
            update.kind.map(|kind| json!(kind.as_str())),
        ),
        (
            "recipient",
            update.recipient.as_deref().map(|text| json!(text)),
        ),
        ("body", update.body.as_deref().map(|text| json!(text))),
        ("schedule_kind", schedule_kind),
        ("run_at", update.at.as_deref().map(|text| json!(text))),
        ("recurrence", recurrence),
        (
            "timezone",
            update.timezone.as_deref().map(|text| json!(text)),
        ),
        (
            "template_id",
            update.template.as_deref().map(|text| json!(text)),
        ),
        ("enabled", enabled),
    ]))
}

fn sun_recurrence(
    sunrise: bool,
    offset_minutes: i32,
    days: &str,
    latitude: Option<f64>,
    longitude: Option<f64>,
) -> Result<Value, Failure> {
    let place = match (latitude, longitude) {
        (None, None) => Value::Null,
        (Some(latitude), Some(longitude)) => json!({"latitude": latitude, "longitude": longitude}),
        _ => {
            return Err(Failure::Usage(
                "Pass --latitude and --longitude together, or neither.".into(),
            ));
        }
    };
    Ok(json!({
        "type": "sun",
        "event": if sunrise { "sunrise" } else { "sunset" },
        "offset_minutes": offset_minutes,
        "days": days,
        "place": place,
    }))
}

pub fn object<const N: usize>(pairs: [(&str, Option<Value>); N]) -> Map<String, Value> {
    pairs
        .into_iter()
        .filter_map(|(key, value)| value.map(|value| (key.to_owned(), value)))
        .collect()
}

fn fallback_name(mime: Option<&str>) -> &'static str {
    match mime {
        Some("image/jpeg") => "attachment.jpg",
        Some("image/png") => "attachment.png",
        Some("image/webp") => "attachment.webp",
        Some("image/gif") => "attachment.gif",
        Some("application/pdf") => "attachment.pdf",
        Some(audio) if audio.starts_with("audio/") => "attachment.audio",
        _ => "attachment.bin",
    }
}

fn suggested_name(info: &str) -> Option<PathBuf> {
    let value: Value = serde_json::from_str(info).ok()?;
    let name = value.get("file_name")?.as_str()?;
    let name = Path::new(name).file_name()?;
    Some(PathBuf::from(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::Cli;

    #[test]
    fn a_schedule_is_one_of_once_or_a_repeat() {
        let cli = Cli::parse_from([
            "whatomato",
            "schedule",
            "add",
            "--type",
            "contact",
            "--recipient",
            "+880",
            "--body",
            "Hi",
            "--at",
            "2026-12-02T09:00:00+06:00",
            "--cron",
            "0 9 * * *",
        ])
        .unwrap();
        let error = work(&cli.command).unwrap_err();
        assert_eq!(error.code(), 2);
    }

    #[test]
    fn waiting_for_a_message_names_the_tool() {
        let cli = Cli::parse_from([
            "whatomato",
            "messages",
            "wait",
            "--type",
            "contact",
            "--recipient",
            "+8801711111111",
            "--after",
            "A1",
            "--timeout",
            "10",
            "--include-own",
        ])
        .unwrap();
        let Work::Tool { name, arguments } = work(&cli.command).unwrap() else {
            panic!("tool");
        };
        assert_eq!(name, "wait_for_message");
        assert_eq!(arguments["recipient_type"], "contact");
        assert_eq!(arguments["recipient"], "+8801711111111");
        assert_eq!(arguments["after"], "A1");
        assert_eq!(arguments["timeout_seconds"], 10);
        assert_eq!(arguments["include_own"], true);
    }

    #[test]
    fn a_cron_schedule_names_the_tool() {
        let cli = Cli::parse_from([
            "whatomato",
            "schedule",
            "add",
            "--type",
            "group",
            "--recipient",
            "120363",
            "--body",
            "Standup",
            "--cron",
            "0 9 * * 1-5",
            "--timezone",
            "Asia/Dhaka",
        ])
        .unwrap();
        let Work::Tool { name, arguments } = work(&cli.command).unwrap() else {
            panic!("tool");
        };
        assert_eq!(name, "schedule_message");
        assert_eq!(arguments["schedule_kind"], "recurring");
        assert_eq!(arguments["recurrence"]["type"], "cron");
        assert_eq!(arguments["timezone"], "Asia/Dhaka");
    }
}
