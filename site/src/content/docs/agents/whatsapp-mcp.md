---
title: "Without a server: whatsapp-mcp"
description: A single program on your computer that links WhatsApp for your AI apps, for when you don't want to run Whatomato.
---

[whatsapp-mcp](https://github.com/habibium/whatsapp-mcp) is a WhatsApp MCP server in one Rust binary. It links to your own WhatsApp as a device on your computer, and the AI apps on that computer talk to it there. There is no server to host, and you don't sign in to a web app.

## When to use it

Use it when the app is on the same computer as you, and you want WhatsApp connected while that program is running.

Stay with Whatomato when you want any of these:

- WhatsApp connected while the computer is off or asleep. I run a hosted instance at [whatomato.habibium.com](https://whatomato.habibium.com), and you can [run your own](/self-hosting/quickstart/).
- A message that goes out later, or on a repeat. See [Schedule a message](/guides/schedule-a-message/).
- A separate permission for each agent, and an approval you give in the web app. See [Permissions](/agents/permissions/) and [Approvals](/agents/approvals/).

`whatsapp-mcp serve` can keep the program running for as long as the computer is on. Every app that connects still shares one set of permissions, and nothing is scheduled.

## What each one does

| What | whatsapp-mcp | Whatomato |
| --- | --- | --- |
| Where it runs | One program on your computer | A server you host, or the hosted instance |
| When it is connected | While that program is running | Around the clock, including while your phone is asleep |
| History | Imported from your phone when you link, one year by default | Only in chats where you turn [reading](/agents/reading-chats/) on |
| Who may send | One setting for every app that connects | A permission for each agent |
| Before a send | The AI app asks you to confirm | Whatomato waits for your approval |
| Scheduled messages | No | Yes |
| Several agents | They share one WhatsApp connection and the same settings | Each connection has its own key and its own rules |

## Install

The install commands, the tools and the safety defaults are in the [whatsapp-mcp README](https://github.com/habibium/whatsapp-mcp#readme).

WhatsApp doesn't officially allow unofficial clients, and it bans numbers for automation. The same applies here. Read [WhatsApp's rules](/start/whatsapp-risk/) before you link a number.
