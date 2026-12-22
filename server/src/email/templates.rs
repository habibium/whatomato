use anyhow::Context;
use chrono::{DateTime, DurationRound, TimeDelta, Utc};
use url::Url;
use uuid::Uuid;

use super::{Email, LOGO_CID};
use crate::{agents::ApprovalKind, auth::token::Purpose, whatsapp::status::Alert};

const PRODUCT_NAME: &str = "Whatomato";

// Email clients ignore stylesheets and custom properties, so the neutral theme's light values
// are inlined: text primary and secondary, accent, and the border on white.
const FONT: &str =
    "Figtree, -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, Helvetica, Arial, sans-serif";
const TEXT: &str = "#000000";
const MUTED: &str = "#474747";
const ACCENT: &str = "#1b1b1b";
const ON_ACCENT: &str = "#ffffff";
const HAIRLINE: &str = "#ebebeb";

pub fn verify_email(link: &Url) -> Email {
    let expires = in_words(Purpose::VerifyEmail.ttl());
    render(&Layout {
        subject: "Verify your email address",
        heading: "Verify your email address.",
        body: format!(
            "Confirm this address to finish setting up your {PRODUCT_NAME} account. The link expires in {expires}."
        ),
        body_html: None,
        action: "Verify email address",
        link,
        footer: "If you didn't create an account, you can ignore this email.",
    })
}

pub fn reset_password(link: &Url) -> Email {
    let expires = in_words(Purpose::ResetPassword.ttl());
    render(&Layout {
        subject: "Reset your password",
        heading: "Reset your password.",
        body: format!(
            "Someone asked to reset the password for your {PRODUCT_NAME} account. The link works once and expires in {expires}. Resetting it starts a new key for kept WhatsApp messages. Messages kept until then can only be read by connections that already had them."
        ),
        body_html: None,
        action: "Choose a new password",
        link,
        footer: "If it wasn't you, ignore this email and your password stays the same.",
    })
}

/// An account change or sign-in the owner should hear about; the email offers the remedy for one
/// they did not make
#[derive(Clone)]
pub enum SecurityEvent {
    PasswordChanged,
    /// A reset, which drops the owner key. Connections that already had a message keep their copy.
    PasswordReset,
    TwoFactorEnabled,
    TwoFactorDisabled,
    RecoveryCodesRegenerated,
    PasskeyAdded,
    PasskeyRemoved,
    /// A sign-in got the password right, then ran out of second-factor codes
    TooManyWrongCodes,
    /// A sign-in finished with a recovery code, which leaves `remaining` unused
    RecoveryCodeUsed {
        remaining: i64,
    },
    WhatsApp(Alert),
}

impl From<Alert> for SecurityEvent {
    fn from(alert: Alert) -> Self {
        Self::WhatsApp(alert)
    }
}

const RESET_NOW: &str =
    "If this wasn't you, reset your password now, which signs out every device.";
const RESET_THEN_NEW_CODES: &str = "If this wasn't you, reset your password now, which signs out every device, then create new recovery codes.";
const NOTHING_ELSE_TO_DO: &str = "If it was you, there's nothing else to do.";

/// # Errors
/// `app_url` cannot be a base for links.
pub fn security_alert(event: SecurityEvent, app_url: &Url) -> anyhow::Result<Email> {
    let (subject, heading, what, remedy) = match event {
        SecurityEvent::PasswordChanged => (
            "Your password was changed",
            "Your password was changed.",
            format!(
                "The password for your {PRODUCT_NAME} account was changed. Messages it keeps stay readable."
            ),
            RESET_NOW,
        ),
        SecurityEvent::PasswordReset => (
            "Your password was reset",
            "Your password was reset.",
            format!(
                "The password for your {PRODUCT_NAME} account was reset, and every device was signed out. Messages kept until then can only be read by connections that already had them."
            ),
            RESET_NOW,
        ),
        SecurityEvent::TwoFactorEnabled => (
            "Two-step verification is on",
            "Two-step verification is on.",
            format!(
                "Signing in to your {PRODUCT_NAME} account now also asks for a code from an authenticator app."
            ),
            "If this wasn't you, reset your password now, which signs out every device. If two-step verification then keeps you out, ask whoever runs this service to turn it off for you.",
        ),
        SecurityEvent::TwoFactorDisabled => (
            "Two-step verification is off",
            "Two-step verification is off.",
            format!(
                "Signing in to your {PRODUCT_NAME} account no longer asks for a code from an authenticator app."
            ),
            RESET_NOW,
        ),
        SecurityEvent::RecoveryCodesRegenerated => (
            "New recovery codes were created",
            "New recovery codes were created.",
            format!(
                "Your {PRODUCT_NAME} account has a new set of recovery codes, and the old ones stopped working."
            ),
            RESET_THEN_NEW_CODES,
        ),
        SecurityEvent::PasskeyAdded => (
            "A passkey was added to your account",
            "A passkey was added.",
            format!("A new passkey can now sign in to your {PRODUCT_NAME} account."),
            "If this wasn't you, remove it in your security settings first, since it keeps working after a password reset, then reset your password.",
        ),
        SecurityEvent::PasskeyRemoved => (
            "A passkey was removed from your account",
            "A passkey was removed.",
            format!("A passkey can no longer sign in to your {PRODUCT_NAME} account."),
            RESET_NOW,
        ),
        SecurityEvent::TooManyWrongCodes => (
            "Someone entered your password",
            "Someone entered your password.",
            format!(
                "Someone signed in to your {PRODUCT_NAME} account with the right password, then got the two-step verification code wrong too many times, so the sign-in was stopped."
            ),
            "If this wasn't you, someone else knows your password: reset it now, which signs out every device.",
        ),
        SecurityEvent::RecoveryCodeUsed { remaining } => (
            "A recovery code was used to sign in",
            "A recovery code was used.",
            format!(
                "Someone signed in to your {PRODUCT_NAME} account with a recovery code instead of a code from the authenticator app. {}",
                recovery_codes_left(remaining)
            ),
            RESET_THEN_NEW_CODES,
        ),
        SecurityEvent::WhatsApp(alert) => return whatsapp_alert(alert, app_url),
    };
    let (action, path) = if matches!(event, SecurityEvent::PasskeyAdded) {
        ("Review your passkeys", "/settings")
    } else {
        ("Reset your password", "/forgot-password")
    };
    let link = app_url
        .join(path)
        .context("APP_URL cannot be a base for links")?;

    Ok(render(&Layout {
        subject,
        heading,
        body: format!("{what} {remedy}"),
        body_html: None,
        action,
        link: &link,
        footer: NOTHING_ELSE_TO_DO,
    }))
}

fn whatsapp_alert(alert: Alert, app_url: &Url) -> anyhow::Result<Email> {
    // Before the match below, which moves the phone number out of `alert`
    let (action, path) = match alert {
        Alert::Linked { .. } | Alert::TemporaryBan { .. } => {
            ("Review your WhatsApp link", "/whatsapp")
        }
        Alert::UnlinkedFromApp => ("Reset your password", "/forgot-password"),
        Alert::UnlinkedFromPhone | Alert::Replaced => ("Link WhatsApp again", "/whatsapp"),
    };
    let footer = match alert {
        Alert::Linked { .. } | Alert::UnlinkedFromApp | Alert::UnlinkedFromPhone => {
            NOTHING_ELSE_TO_DO
        }
        Alert::Replaced => "Scheduled messages won't send until you link WhatsApp again.",
        Alert::TemporaryBan { .. } => "Pressing Reconnect sooner won't lift the ban.",
    };

    let (subject, heading, what, remedy) = match alert {
        // The library reports the number as digits, without the plus
        Alert::Linked { phone_number } => (
            "WhatsApp was linked to your account",
            "WhatsApp was linked.",
            format!(
                "The WhatsApp number +{phone_number} was linked to your {PRODUCT_NAME} account."
            ),
            format!(
                "If this wasn't you, unlink it in {PRODUCT_NAME}, reset your password, and remove the device under Linked devices in WhatsApp on your phone."
            ),
        ),
        Alert::UnlinkedFromApp => (
            "WhatsApp was unlinked from your account",
            "WhatsApp was unlinked.",
            format!(
                "WhatsApp was unlinked from your {PRODUCT_NAME} account. Scheduled messages won't send until you link it again."
            ),
            RESET_NOW.into(),
        ),
        Alert::UnlinkedFromPhone => (
            "WhatsApp was unlinked from your phone",
            "WhatsApp was unlinked from your phone.",
            format!(
                "The {PRODUCT_NAME} device was removed from Linked devices on your phone, or WhatsApp logged it out. Scheduled messages won't send until you link WhatsApp again."
            ),
            format!(
                "If this wasn't you, link WhatsApp again in {PRODUCT_NAME} and check Linked devices for any device you don't recognise."
            ),
        ),
        Alert::Replaced => (
            "Another session took over your WhatsApp link",
            "Another session took over your WhatsApp link.",
            format!(
                "Another session took over the keys that link {PRODUCT_NAME} to your WhatsApp, so they're in use somewhere else."
            ),
            format!(
                "Unlink WhatsApp in {PRODUCT_NAME} and link it again, which issues new keys, then reset your password."
            ),
        ),
        Alert::TemporaryBan { until } => (
            "WhatsApp temporarily banned your account",
            "WhatsApp temporarily banned your account.",
            format!(
                "WhatsApp banned your account until {}, so scheduled messages are paused.",
                in_utc(until)
            ),
            format!(
                "Wait until then: {PRODUCT_NAME} reconnects only when you press Reconnect after that time."
            ),
        ),
    };
    let link = app_url
        .join(path)
        .context("APP_URL cannot be a base for links")?;

    Ok(render(&Layout {
        subject,
        heading,
        body: format!("{what} {remedy}"),
        body_html: None,
        action,
        link: &link,
        footer,
    }))
}

/// Something about an AI agent connection the owner should hear of. `name` is the owner's own
/// label for the connection, escaped before it lands in markup.
pub enum AgentAlert<'a> {
    Created {
        name: &'a str,
    },
    PermissionsChanged {
        name: &'a str,
    },
    KeyReplaced {
        name: &'a str,
        /// The connection had expired, so the new key brought it back
        had_expired: bool,
    },
    /// `kind` says what waits; the email never holds the message's text
    ApprovalWaiting {
        name: &'a str,
        kind: ApprovalKind,
        approval_id: Uuid,
    },
}

const PAUSE_AGENTS: &str = "If this wasn't you, pause all agents on the Agents page in Whatomato, then change your password.";

/// # Errors
/// `app_url` cannot be a base for links.
pub fn agent_alert(alert: &AgentAlert, app_url: &Url) -> anyhow::Result<Email> {
    let (subject, heading, what, remedy, action, path, footer) = match alert {
        AgentAlert::Created { name } => (
            "An AI agent was connected to your account",
            "An AI agent was connected.",
            format!(
                "A connection named \u{201c}{name}\u{201d} was created in your {PRODUCT_NAME} account. An AI agent connected through it can now use your WhatsApp within the permissions you chose."
            ),
            PAUSE_AGENTS,
            "Review your agents",
            "/agents".to_owned(),
            NOTHING_ELSE_TO_DO,
        ),
        AgentAlert::PermissionsChanged { name } => (
            "An AI agent's permissions were changed",
            "An AI agent's permissions were changed.",
            format!(
                "What the connection \u{201c}{name}\u{201d} may do in your {PRODUCT_NAME} account was changed, and the new permissions apply from its next request."
            ),
            PAUSE_AGENTS,
            "Review your agents",
            "/agents".to_owned(),
            NOTHING_ELSE_TO_DO,
        ),
        AgentAlert::KeyReplaced { name, had_expired } => (
            "An AI agent's key was replaced",
            "An AI agent's key was replaced.",
            if *had_expired {
                format!(
                    "The connection \u{201c}{name}\u{201d} in your {PRODUCT_NAME} account had expired. It got a new key, so an AI agent with that key can use your WhatsApp again, within the permissions the connection had."
                )
            } else {
                format!(
                    "The connection \u{201c}{name}\u{201d} in your {PRODUCT_NAME} account got a new key, and its old key stopped working. The agent needs the new key to keep working."
                )
            },
            PAUSE_AGENTS,
            "Review your agents",
            "/agents".to_owned(),
            NOTHING_ELSE_TO_DO,
        ),
        AgentAlert::ApprovalWaiting {
            name,
            kind,
            approval_id,
        } => {
            let (subject, heading, asked, action) = match kind {
                ApprovalKind::Send => (
                    "A message is waiting for your approval",
                    "A message is waiting for your approval.",
                    "asked to send a message from your WhatsApp. It won't go out unless you approve it within 24 hours.",
                    "Review the message",
                ),
                ApprovalKind::ScheduleCreate => (
                    "A new scheduled message is waiting for your approval",
                    "A new scheduled message is waiting for your approval.",
                    "asked to schedule a new message from your WhatsApp. It won't be scheduled unless you approve it within 24 hours.",
                    "Review the scheduled message",
                ),
                ApprovalKind::ScheduleUpdate => (
                    "A change to a scheduled message is waiting for your approval",
                    "A change to a scheduled message is waiting for your approval.",
                    "asked to change one of your scheduled messages. It stays as it is unless you approve the change within 24 hours.",
                    "Review the change",
                ),
                ApprovalKind::React => (
                    "A reaction is waiting for your approval",
                    "A reaction is waiting for your approval.",
                    "asked to react to a message from your WhatsApp. It won't go out unless you approve it within 24 hours.",
                    "Review the reaction",
                ),
            };
            (
                subject,
                heading,
                format!("The AI agent connected as \u{201c}{name}\u{201d} {asked}"),
                "If you didn't connect this agent, pause all agents on the Agents page in Whatomato, then change your password.",
                action,
                format!("/agents?approval={approval_id}"),
                "Other requests in the next hour won't send another email; they wait on the same page.",
            )
        }
    };
    let link = app_url
        .join(&path)
        .context("APP_URL cannot be a base for links")?;
    let body = format!("{what} {remedy}");

    Ok(render(&Layout {
        subject,
        heading,
        body_html: Some(escape(&body)),
        body,
        action,
        link: &link,
        footer,
    }))
}

struct Layout<'a> {
    subject: &'static str,
    heading: &'static str,
    body: String,
    /// When `body` holds text someone typed, escaped for markup
    body_html: Option<String>,
    action: &'static str,
    link: &'a Url,
    footer: &'static str,
}

fn render(layout: &Layout) -> Email {
    let Layout {
        subject,
        heading,
        body,
        body_html,
        action,
        link,
        footer,
    } = layout;
    let link = escape(link.as_str());

    let text = format!(
        "{heading}\n\n{body}\n\n{action}: {}\n\n{footer}\n",
        layout.link
    );
    let body = body_html.as_ref().unwrap_or(body);

    // Tables and inline styles are what every client, Outlook included, lays out the same way
    let html = format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="color-scheme" content="light">
<meta name="supported-color-schemes" content="light">
<title>{subject}</title>
</head>
<body style="margin:0;padding:0;background:#ffffff;">
<div style="display:none;max-height:0;overflow:hidden;">{body}</div>
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0" style="background:#ffffff;">
<tr><td align="center" style="padding:48px 24px;">
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0" style="max-width:480px;font-family:{FONT};color:{TEXT};">
<tr><td style="padding-bottom:40px;">
<table role="presentation" cellpadding="0" cellspacing="0" border="0"><tr>
<td valign="middle" style="width:24px;"><img src="cid:{LOGO_CID}" width="24" height="24" alt="" style="display:block;border:0;outline:none;"></td>
<td valign="middle" style="padding-left:8px;font-size:15px;line-height:20px;font-weight:600;letter-spacing:-0.012em;">{PRODUCT_NAME}</td>
</tr></table>
</td></tr>
<tr><td style="padding-bottom:12px;font-size:24px;line-height:30px;font-weight:600;letter-spacing:-0.02em;">{heading}</td></tr>
<tr><td style="padding-bottom:28px;font-size:15px;line-height:24px;color:{MUTED};">{body}</td></tr>
<tr><td style="padding-bottom:28px;">
<a href="{link}" style="display:inline-block;padding:12px 20px;border-radius:10px;background:{ACCENT};color:{ON_ACCENT};font-size:15px;line-height:20px;font-weight:600;text-decoration:none;">{action}</a>
</td></tr>
<tr><td style="padding-bottom:32px;font-size:13px;line-height:20px;color:{MUTED};">Or paste this link into your browser:<br><a href="{link}" style="color:{TEXT};word-break:break-all;">{link}</a></td></tr>
<tr><td style="padding-top:20px;border-top:1px solid {HAIRLINE};font-size:13px;line-height:20px;color:{MUTED};">{footer}</td></tr>
</table>
</td></tr>
</table>
</body>
</html>
"#
    );

    Email {
        subject,
        text,
        html,
    }
}

fn recovery_codes_left(remaining: i64) -> String {
    match remaining {
        0 => "No recovery codes are left.".into(),
        1 => "1 recovery code is left.".into(),
        remaining => format!("{remaining} recovery codes are left."),
    }
}

fn in_words(duration: TimeDelta) -> String {
    match duration.num_hours() {
        1 => "an hour".into(),
        hours => format!("{hours} hours"),
    }
}

/// Rounded up to the minute, so a time to wait for is never stated early
fn in_utc(time: DateTime<Utc>) -> String {
    let time = time
        .duration_round_up(TimeDelta::minutes(1))
        .unwrap_or(time);
    time.format("%-d %b %Y, %H:%M UTC").to_string()
}

/// `APP_URL` is operator input, so the link is escaped before it lands in markup
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            c => escaped.push(c),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};
    use url::Url;

    use super::{
        AgentAlert, RESET_NOW, SecurityEvent, agent_alert, escape, reset_password, security_alert,
        verify_email,
    };
    use crate::{agents::ApprovalKind, whatsapp::status::Alert};

    const PHONE: &str = "8801700000000";

    fn every_event() -> [SecurityEvent; 14] {
        [
            SecurityEvent::PasswordChanged,
            SecurityEvent::PasswordReset,
            SecurityEvent::TwoFactorEnabled,
            SecurityEvent::TwoFactorDisabled,
            SecurityEvent::RecoveryCodesRegenerated,
            SecurityEvent::PasskeyAdded,
            SecurityEvent::PasskeyRemoved,
            SecurityEvent::TooManyWrongCodes,
            SecurityEvent::RecoveryCodeUsed { remaining: 9 },
            SecurityEvent::WhatsApp(Alert::Linked {
                phone_number: PHONE.into(),
            }),
            SecurityEvent::WhatsApp(Alert::UnlinkedFromApp),
            SecurityEvent::WhatsApp(Alert::UnlinkedFromPhone),
            SecurityEvent::WhatsApp(Alert::Replaced),
            SecurityEvent::WhatsApp(Alert::TemporaryBan {
                until: utc("2026-11-01T14:00:00Z"),
            }),
        ]
    }

    fn utc(rfc3339: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(rfc3339).unwrap().to_utc()
    }

    fn alert_text(event: SecurityEvent) -> String {
        let app_url = Url::parse("https://example.com/").unwrap();
        security_alert(event, &app_url).unwrap().text
    }

    #[test]
    fn escapes_markup() {
        assert_eq!(escape(r#"a&b<c>"d'"#), "a&amp;b&lt;c&gt;&quot;d&#39;");
    }

    #[test]
    fn link_is_in_both_parts_and_escaped_in_html() {
        let link = Url::parse("https://example.com/verify-email?token=abc&x=1").unwrap();
        let email = verify_email(&link);

        assert!(
            email
                .text
                .contains("https://example.com/verify-email?token=abc&x=1")
        );
        assert!(
            email
                .html
                .contains(r#"href="https://example.com/verify-email?token=abc&amp;x=1""#)
        );
    }

    #[test]
    fn copy_quotes_how_long_each_link_lasts() {
        let link = Url::parse("https://example.com/").unwrap();

        assert!(verify_email(&link).text.contains("expires in 24 hours"));
        assert!(reset_password(&link).text.contains("expires in an hour"));
    }

    #[test]
    fn security_alert_links_to_a_password_reset() {
        let app_url = Url::parse("https://example.com/").unwrap();
        let email = security_alert(SecurityEvent::TwoFactorDisabled, &app_url).unwrap();

        assert!(email.text.contains("https://example.com/forgot-password"));
    }

    #[test]
    fn every_security_alert_renders_both_parts_with_a_remedy() {
        let app_url = Url::parse("https://example.com/").unwrap();

        for event in every_event() {
            let could_be_the_owner = !matches!(
                event,
                SecurityEvent::WhatsApp(Alert::Replaced | Alert::TemporaryBan { .. })
            );
            let email = security_alert(event, &app_url).unwrap();
            let paragraphs: Vec<&str> = email.text.trim_end().split("\n\n").collect();
            let [heading, body, action, footer] = paragraphs[..] else {
                panic!("unexpected layout: {}", email.text);
            };
            let (_, link) = action.split_once(": ").unwrap();

            assert_eq!(
                body.contains("If this wasn't you"),
                could_be_the_owner,
                "{}",
                email.subject
            );
            assert!(
                email
                    .html
                    .contains(&format!("<title>{}</title>", email.subject))
            );
            for part in [heading, body, footer] {
                assert!(email.html.contains(part));
            }
            assert!(email.html.contains(&format!(r#"href="{link}""#)));
        }
    }

    #[test]
    fn each_security_alert_offers_a_remedy_that_works_for_it() {
        let passkey = alert_text(SecurityEvent::PasskeyAdded);
        assert!(passkey.contains("remove it in your security settings first"));
        assert!(passkey.contains("Review your passkeys: https://example.com/settings"));

        assert!(
            alert_text(SecurityEvent::TwoFactorEnabled)
                .contains("ask whoever runs this service to turn it off for you")
        );
        assert!(
            alert_text(SecurityEvent::TooManyWrongCodes)
                .contains("someone else knows your password: reset it now")
        );
        for event in [
            SecurityEvent::RecoveryCodesRegenerated,
            SecurityEvent::RecoveryCodeUsed { remaining: 9 },
        ] {
            assert!(alert_text(event).contains("then create new recovery codes"));
        }
        for event in [
            SecurityEvent::PasswordChanged,
            SecurityEvent::PasswordReset,
            SecurityEvent::TwoFactorDisabled,
            SecurityEvent::PasskeyRemoved,
        ] {
            let text = alert_text(event);
            assert!(text.contains(RESET_NOW));
            assert!(text.contains("Reset your password: https://example.com/forgot-password"));
        }
    }

    #[test]
    fn recovery_code_alert_says_how_many_are_left() {
        for (remaining, left) in [
            (0, "No recovery codes are left."),
            (1, "1 recovery code is left."),
            (9, "9 recovery codes are left."),
        ] {
            assert!(alert_text(SecurityEvent::RecoveryCodeUsed { remaining }).contains(left));
        }
    }

    #[test]
    fn each_whatsapp_alert_says_what_happened_and_what_to_do() {
        let app_url = Url::parse("https://example.com/").unwrap();
        let cases = [
            (
                Alert::Linked {
                    phone_number: PHONE.into(),
                },
                "WhatsApp was linked to your account",
                vec![
                    "The WhatsApp number +8801700000000 was linked to your",
                    "If this wasn't you, unlink it in",
                    "reset your password, and remove the device under Linked devices in WhatsApp on your phone.",
                    "Review your WhatsApp link: https://example.com/whatsapp",
                ],
            ),
            (
                Alert::UnlinkedFromApp,
                "WhatsApp was unlinked from your account",
                vec![
                    "Scheduled messages won't send until you link it again.",
                    RESET_NOW,
                    "Reset your password: https://example.com/forgot-password",
                ],
            ),
            (
                Alert::UnlinkedFromPhone,
                "WhatsApp was unlinked from your phone",
                vec![
                    "device was removed from Linked devices on your phone, or WhatsApp logged it out.",
                    "If this wasn't you, link WhatsApp again in",
                    "and check Linked devices for any device you don't recognise.",
                    "Link WhatsApp again: https://example.com/whatsapp",
                ],
            ),
            (
                Alert::Replaced,
                "Another session took over your WhatsApp link",
                vec![
                    "so they're in use somewhere else.",
                    "and link it again, which issues new keys, then reset your password.",
                    "Link WhatsApp again: https://example.com/whatsapp",
                    "Scheduled messages won't send until you link WhatsApp again.",
                ],
            ),
            (
                Alert::TemporaryBan {
                    until: utc("2026-11-01T14:00:00Z"),
                },
                "WhatsApp temporarily banned your account",
                vec![
                    "WhatsApp banned your account until 1 Nov 2026, 14:00 UTC, so scheduled messages are paused.",
                    "reconnects only when you press Reconnect after that time.",
                    "Review your WhatsApp link: https://example.com/whatsapp",
                    "Pressing Reconnect sooner won't lift the ban.",
                ],
            ),
        ];

        for (alert, subject, phrases) in cases {
            let email = security_alert(alert.into(), &app_url).unwrap();
            assert_eq!(email.subject, subject);
            for phrase in phrases {
                assert!(email.text.contains(phrase), "{subject}: {phrase}");
            }
        }
    }

    #[test]
    fn ban_alert_states_its_end_in_utc_never_early() {
        for until in [
            "2026-11-01T20:00:00+06:00",
            "2026-11-01T13:59:01Z",
            "2026-11-01T14:00:00Z",
        ] {
            let text = alert_text(Alert::TemporaryBan { until: utc(until) }.into());
            assert!(text.contains("until 1 Nov 2026, 14:00 UTC,"), "{until}");
        }
    }

    #[test]
    fn each_agent_alert_names_the_connection_and_says_what_to_do() {
        let app_url = Url::parse("https://example.com/").unwrap();
        let name = "Claude <script>";
        let approval_id = uuid::Uuid::nil();
        let cases = [
            (
                AgentAlert::Created { name },
                "An AI agent was connected to your account",
                "https://example.com/agents",
            ),
            (
                AgentAlert::PermissionsChanged { name },
                "An AI agent's permissions were changed",
                "https://example.com/agents",
            ),
            (
                AgentAlert::KeyReplaced {
                    name,
                    had_expired: false,
                },
                "An AI agent's key was replaced",
                "https://example.com/agents",
            ),
            (
                AgentAlert::KeyReplaced {
                    name,
                    had_expired: true,
                },
                "An AI agent's key was replaced",
                "https://example.com/agents",
            ),
            (
                AgentAlert::ApprovalWaiting {
                    name,
                    kind: ApprovalKind::Send,
                    approval_id,
                },
                "A message is waiting for your approval",
                "https://example.com/agents?approval=00000000-0000-0000-0000-000000000000",
            ),
            (
                AgentAlert::ApprovalWaiting {
                    name,
                    kind: ApprovalKind::ScheduleCreate,
                    approval_id,
                },
                "A new scheduled message is waiting for your approval",
                "https://example.com/agents?approval=00000000-0000-0000-0000-000000000000",
            ),
            (
                AgentAlert::ApprovalWaiting {
                    name,
                    kind: ApprovalKind::ScheduleUpdate,
                    approval_id,
                },
                "A change to a scheduled message is waiting for your approval",
                "https://example.com/agents?approval=00000000-0000-0000-0000-000000000000",
            ),
        ];
        for (alert, subject, link) in cases {
            let email = agent_alert(&alert, &app_url).unwrap();
            assert_eq!(email.subject, subject);
            assert!(
                email.text.contains("\u{201c}Claude <script>\u{201d}"),
                "{subject}"
            );
            assert!(email.text.contains("pause all agents"), "{subject}");
            assert!(email.text.contains("change your password"), "{subject}");
            assert!(email.text.contains(link), "{subject}");
            assert!(email.html.contains("Claude &lt;script&gt;"), "{subject}");
            assert!(!email.html.contains("<script>"), "{subject}");
        }
    }
}
