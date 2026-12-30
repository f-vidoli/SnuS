# SnuS (Python)

A small server for a community, with a website, a Telegram bot and features written as Python modules.

## Start

```bash
python -m venv .venv
. .venv/bin/activate            # Windows: .venv\Scripts\activate
pip install -r requirements.txt
python server.py
```

Open http://localhost:8787. For the bot, create a token with @BotFather and put it in `tokens.json` next to `server.py`: `{"telegram": "your-token"}`. It is optional. Never commit that file. **The first account registered becomes admin**, though an admin can install modules from GitHub.

Use it only on a trusted network. It has no HTTPS or login rate limit and runs Flask's development server.

## Files

| Path | What it is |
|---|---|
| `server.py` | Web API, storage and module loading |
| `modules/` | One `name.py` or `name/main.py` per module |
| `modules/telegram/` | The bot and its texts (`personality.json`) |
| `modules/site/` | The website module (`static/` holds the pages and `look.json`) |
| `data/` | Database and session secret, created on first run |

## Customize

- **Bot texts:** edit `modules/telegram/personality.json`. Changes apply on the next message. Keep `{placeholders}`.
- **Site:** edit `modules/site/static/look.json` (name, language code, colors, corner radius, font, footer) and reload. `language` does not translate the page text.

## Using the bot

Account and module commands work in private chats. Send `/help` for the list.

- `/register NAME PASSWORD` or `/login NAME PASSWORD`
- `/link CODE` with a code from the site
- `module` runs the module's default, or shows its functions
- `module function [values]` runs a function and asks for what is missing (`/` is optional)
- `/cancel` stops a question or conversation
- `/subscribe module` sends you the module's new posts

## Backup

Stop the server, then copy `data/`, `modules/`.

## Not available yet

Entries, puppet pages, module removal and other admin tools.

## Install modules from GitHub

As admin, paste `https://github.com/owner/repo` (or `.../tree/branch/folder`) into the site. The folder needs a `main.py` defining `mod`. Tick **Replace** to update. Installing runs that code on your server, so install only code you trust. Python dependencies are not installed automatically.
