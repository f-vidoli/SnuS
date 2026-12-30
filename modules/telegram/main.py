"""Telegram output. Set TELEGRAM_BOT_TOKEN to enable it.

Everything works in private chats only, so passwords and accounts stay out of groups.
A chat is "logged in" when the links table ties it to a user.
"""
import asyncio, inspect, json, os, threading, time
from pathlib import Path

from server import (CALLER, Ask, BOT, LINK_CODES, MODULES, PUBLISH_HOOKS, TIMEOUT, Module,
                    check_login, create_user, db, log, run_command)

mod = Module("Telegram bot: accounts, subscriptions, module commands")

TEMPLATES = Path(__file__).with_name("personality.json")

# Telegram's command menu and the buttons under the typing bar. Both are kept on
# Telegram's servers, so they must be refreshed when this bot's commands change.
COMMANDS = {
    "start": "Welcome and start",
    "help": "Show commands",
    "register": "Create an account",
    "login": "Log in",
    "link": "Link with a code from the site",
    "logout": "Log out",
    "unlink": "Log out",
    "me": "Current account",
    "whoami": "Current account",
    "modules": "Browse and run modules",
    "call": "Run a module function",
    "subscribe": "Subscribe to a module",
    "unsubscribe": "Unsubscribe from a module",
    "subscriptions": "My subscriptions",
    "feed": "Latest updates",
    "events": "Latest updates",
    "cancel": "Cancel the current question",
}
BUTTONS = (("🧩 Modules", "📡 Events"), ("👤 Account", "❓ Help"))


def persistent_keyboard():
    """The current reply buttons; sending it replaces any keyboard from an older bot."""
    from telegram import ReplyKeyboardMarkup
    return ReplyKeyboardMarkup([list(row) for row in BUTTONS],
                               resize_keyboard=True, is_persistent=True)


def reply_rows(spec):
    """None keeps the persistent buttons; [] hides them; labels or rows replace them."""
    if spec is None:
        return None
    if not spec:
        return []
    if isinstance(spec[0], (list, tuple)):
        return [list(row) for row in spec]
    return [list(spec)]


def temporary_keyboard(rows):
    """Reply markup for the duration of a question (not persistent across restarts)."""
    from telegram import ReplyKeyboardMarkup, ReplyKeyboardRemove
    return ReplyKeyboardRemove() if not rows else ReplyKeyboardMarkup(rows, resize_keyboard=True)


def short(value):
    """Keep callback data inside Telegram's 64-byte limit."""
    text = str(value)
    while len(text.encode("utf-8")) > 60:
        text = text[:-1]
    return text


def option_rows(spec):
    """[(label, callback_data)] from labels or (label, value) pairs."""
    return [(str(p[0]), short(p[1])) if isinstance(p, (list, tuple)) else (short(p), short(p))
            for p in (spec or [])]


class Blank(dict):
    """Leave unknown {placeholders} visible instead of crashing."""
    def __missing__(self, key):
        return "{" + key + "}"


def t(key, **values):
    """The template for key, filled in. Read each time, so edits apply without a restart."""
    try:
        template = json.loads(TEMPLATES.read_text(encoding="utf-8"))[key]
        return template.format_map(Blank(values))
    except Exception:
        log.exception("bad or missing template %s", key)
        return key


# ---------- helpers ----------
def account(update):
    """The user linked to this chat, or None."""
    rows = db("SELECT users.* FROM links JOIN users ON users.id=links.user_id WHERE chat_id=?",
              update.effective_chat.id)
    return rows[0] if rows else None


async def say(update, text, buttons=None, keyboard=None):
    """Send text with inline buttons, temporary reply buttons, or the persistent buttons."""
    if buttons:
        from telegram import InlineKeyboardButton, InlineKeyboardMarkup
        markup = InlineKeyboardMarkup([[InlineKeyboardButton(a, callback_data=b)] for a, b in buttons])
    elif keyboard is not None:
        markup = temporary_keyboard(keyboard)
    else:
        markup = persistent_keyboard()
    await update.effective_message.reply_text(text[:4000], reply_markup=markup)


def connect(update, user_id):
    db("INSERT OR REPLACE INTO links VALUES(?,?)", update.effective_chat.id, user_id)


def render(result):
    """Turn a command result into chat text, including the three snus output modes."""
    if isinstance(result, dict):
        out = result.get("output", result)
        if out.get("mode") == "output-dependent":
            out = out.get("outputs", {}).get("telegram") or out.get("outputs", {}).get("site") or {}
        out = out.get("abstract", out)
        if "title" in out or "body" in out:
            return f"{out.get('title', '')}\n\n{out.get('body', '')}".strip()
        if "reply" in out:
            return str(out["reply"])
    if result is None:
        return t("done")
    return result if isinstance(result, str) else json.dumps(result, indent=2, ensure_ascii=False)


# ---------- accounts ----------
async def start(update, context):
    await say(update, t("start"))

async def help(update, context):
    await say(update, t("help"))


async def register(update, context):
    await credentials(update, context, new=True)


async def login(update, context):
    await credentials(update, context, new=False)


async def credentials(update, context, new):
    args = list(context.args)
    try:
        await update.effective_message.delete()      # do not leave the password in the chat
    except Exception:
        log.warning("could not delete a password message")
    chat = update.effective_chat
    if len(args) != 2:
        return await chat.send_message(t("credentials_usage"), reply_markup=persistent_keyboard())
    try:
        if new:
            await asyncio.to_thread(create_user, *args)
        user = await asyncio.to_thread(check_login, *args)
        if not user:
            return await chat.send_message(t("wrong_password"), reply_markup=persistent_keyboard())
    except ValueError as error:
        return await chat.send_message(str(error), reply_markup=persistent_keyboard())
    connect(update, user["id"])
    await chat.send_message(t("logged_in", username=user["username"]), reply_markup=persistent_keyboard())


async def link(update, context):
    user_id, expires = LINK_CODES.pop(context.args[0] if context.args else "", (None, 0))
    if expires < time.time():
        return await say(update, t("link_help"))
    connect(update, user_id)
    await say(update, t("linked"))


async def logout(update, context):
    db("DELETE FROM links WHERE chat_id=?", update.effective_chat.id)
    context.user_data.clear()
    await say(update, t("logged_out"))


async def me(update, context):
    user = account(update)
    await say(update, f"{user['username']}{' (admin)' if user['admin'] else ''}" if user
              else t("not_logged_in"))


# ---------- subscriptions and feed ----------
def set_subscription(user, name, on):
    if name not in MODULES:
        return t("unknown_module")
    if on:
        db("INSERT OR IGNORE INTO subs VALUES(?,?)", user["id"], name)
        return t("subscribed", module=name)
    db("DELETE FROM subs WHERE user_id=? AND module=?", user["id"], name)
    return t("unsubscribed", module=name)


async def subscribe(update, context):
    """Handles both /subscribe and /unsubscribe."""
    user = account(update)
    if not user:
        return await say(update, t("login_first"))
    on = update.effective_message.text.startswith("/subscribe")
    await say(update, set_subscription(user, " ".join(context.args), on))


async def subscriptions(update, context):
    user = account(update)
    if not user:
        return await say(update, t("login_first"))
    rows = db("SELECT module FROM subs WHERE user_id=?", user["id"])
    await say(update, "\n".join(r["module"] for r in rows) or t("no_subscriptions"))


async def feed(update, context):
    rows = db("SELECT module,title,body FROM feed ORDER BY published_at DESC LIMIT 5")
    await say(update, "\n\n".join(t("feed_item", **r) for r in rows)
              or t("feed_empty"))


# ---------- running module commands ----------
async def modules(update, context):
    await say(update, t("modules"), [(n, f"m:{n}") for n, m in MODULES.items() if m.commands])


async def begin(update, context, name, command, args):
    """Remember the command, then ask for any missing arguments one at a time."""
    if not account(update):
        return await say(update, t("login_first"))
    if name not in MODULES or command not in MODULES[name].commands:
        return await say(update, t("unknown_command"))
    context.user_data["pending"] = {"module": name, "command": command, "args": args, "skipped": set()}
    await proceed(update, context)


async def proceed(update, context):
    p = context.user_data["pending"]
    owner = MODULES[p["module"]]
    fn = owner.commands[p["command"]]
    for param in inspect.signature(fn).parameters.values():
        if param.name in p["args"] or param.name in p["skipped"]:
            continue
        p["asking"] = param.name
        buttons = [(t("yes"), "a:true"), (t("no"), "a:false")] if param.annotation is bool else []
        if param.default is not param.empty:
            buttons.append((t("skip"), "skip"))
        return await say(update, t("ask", name=param.name.replace("_", " ")), buttons)
    context.user_data.pop("pending")
    await finish(update, context, p["module"], run_command, owner, fn, p["args"])


async def ask_user(update, ask):
    """Show an Ask question with temporary reply buttons and inline options."""
    rows, options = reply_rows(ask.buttons), option_rows(ask.options)
    if options:
        await say(update, ask.question, buttons=options)
        if rows is not None:
            await update.effective_chat.send_message("Buttons updated.",
                                                     reply_markup=temporary_keyboard(rows))
    else:
        await say(update, ask.question, keyboard=rows)
    return rows is not None


async def finish(update, context, name, work, *args):
    """Run module code off the event loop. If it returns Ask, keep grabbing input."""
    try:
        result = await asyncio.to_thread(work, *args)
    except Exception as error:
        log.exception("module %s failed", name)
        return await say(update, t("failed", error=str(error) or "timed out"))
    if isinstance(result, Ask):
        p = context.user_data["pending"] = {"module": name, "then": result.then}
        p["temp_buttons"] = await ask_user(update, result)
        return
    await say(update, render(result))


async def call(update, context):
    if len(context.args) < 2:
        return await say(update, t("call_usage"))
    name, command, *rest = context.args
    await begin(update, context, name, command, dict(a.split("=", 1) for a in rest if "=" in a))


async def route(update, context):
    """All other text: an answer to a module, or "[/]module [function] [values]"."""
    text = update.effective_message.text.strip()
    if text in BUTTON_COMMANDS:                 # persistent keyboard buttons
        p = context.user_data.pop("pending", None)
        if p and p.get("temp_buttons"):
            await say(update, "Buttons updated.")   # restore the persistent buttons
        return await BUTTON_COMMANDS[text](update, context)
    p = context.user_data.get("pending")
    if p and not text.startswith("/"):              # the module has grabbed the input
        if "then" in p:
            context.user_data.pop("pending")
            return await finish(update, context, p["module"],
                                MODULES[p["module"]].run, p["then"], text)
        p["args"][p["asking"]] = text
        return await proceed(update, context)

    words = text.split()
    name = words[0].lstrip("/").split("@")[0].lower()
    name = next((n for n in MODULES if n.lower() == name), None)
    if not name:
        return await say(update, t("unknown_text"))
    if p and p.get("temp_buttons"):
        await say(update, "Buttons updated.")       # restore the persistent buttons
    context.user_data.pop("pending", None)          # a new request replaces the old one
    owner = MODULES[name]
    if not owner.typed and len(words) > 1 and words[1] in owner.commands:
        return await begin(update, context, name, words[1],
                           parse(owner.commands[words[1]], words[2:]))
    if owner.typed:                                 # the module parses the words itself
        if not account(update):
            return await say(update, t("login_first"))
        CALLER.set(account(update))
        return await finish(update, context, name, owner.run, owner.typed, words[1:])
    if "telegram" in owner.uis and inspect.iscoroutinefunction(owner.uis["telegram"]):
        context.args = words[1:]                    # the module's own handler
        return await isolated(name, owner.uis["telegram"])(update, context)
    if owner.main:
        return await begin(update, context, name, owner.main,
                           parse(owner.commands[owner.main], words[1:]))
    await show_module(update, name)


def parse(fn, words):
    """Accept name=value or plain values in order. The last parameter takes the rest."""
    names = list(inspect.signature(fn).parameters)
    args, plain = {}, []
    for word in words:
        key, equals, value = word.partition("=")
        if equals and key in names:
            args[key] = value
        else:
            plain.append(word)
    free = [n for n in names if n not in args]
    for i, key in enumerate(free):
        if i < len(plain):
            args[key] = " ".join(plain[i:]) if i == len(free) - 1 else plain[i]
    return args


async def show_module(update, name):
    owner = MODULES[name]
    rows = [(c, f"f:{name}:{c}") for c in owner.commands]
    rows += [(t("subscribe_button"), f"s:{name}"), (t("unsubscribe_button"), f"u:{name}")]
    await say(update, owner.description or name, rows)


async def cancel(update, context):
    context.user_data.pop("pending", None)
    await say(update, t("cancelled"))


# Persistent keyboard labels kept from the old bot, linked to the current commands.
BUTTON_COMMANDS = {"🧩 Modules": modules, "📡 Events": feed,
                   "👤 Account": me, "❓ Help": help}


async def button(update, context):
    """Inline button presses: m=module, f=function, s/u=(un)subscribe, a/skip/o=answer."""
    await update.callback_query.answer()
    if update.effective_chat.type != "private":
        return
    kind, _, value = update.callback_query.data.partition(":")
    p = context.user_data.get("pending")
    if kind == "m" and value in MODULES:
        await show_module(update, value)
    elif kind == "f":
        await begin(update, context, *value.split(":", 1), {})
    elif kind in ("s", "u"):
        user = account(update)
        await say(update, set_subscription(user, value, kind == "s") if user else t("login_first"))
    elif kind == "a" and p:
        p["args"][p["asking"]] = value
        await proceed(update, context)
    elif kind == "o" and p and "then" in p:
        context.user_data.pop("pending")
        return await finish(update, context, p["module"],
                            MODULES[p["module"]].run, p["then"], value)
    elif kind == "skip" and p:
        p["skipped"].add(p["asking"])
        await proceed(update, context)


# ---------- startup ----------
async def sync_commands(app, builtins):
    """Compare getMyCommands with this version's commands and replace them if stale."""
    wanted = [(cmd, COMMANDS[cmd]) for cmd in builtins]
    try:
        current = [(c.command, c.description) for c in await app.bot.get_my_commands()]
        if current == wanted:
            return False
        await app.bot.set_my_commands(wanted)
        log.info("updated Telegram command menu (%d commands)", len(wanted))
    except Exception:
        log.exception("could not update Telegram command menu")
        return False
    return True


def isolated(name, handler):
    """Wrap another module's handler so its errors and hangs stay contained."""
    async def run(update, context):
        try:
            if update.effective_chat:              # private chats only carry an identity
                CALLER.set(account(update) if update.effective_chat.type == "private" else None)
            await asyncio.wait_for(handler(update, context), TIMEOUT)
        except Exception:
            log.exception("telegram handler of %s failed", name)
            if update.effective_message:
                await update.effective_message.reply_text(t("handler_failed", module=name))
    return run


async def bot(token):
    from telegram.ext import (Application, BaseHandler, CallbackQueryHandler,
                              CommandHandler, MessageHandler, filters)

    app = Application.builder().token(token).build()
    private = filters.ChatType.PRIVATE
    builtins = {"start": start, "help": help, "register": register, "login": login, "link": link,
                "logout": logout, "unlink": logout, "me": me, "whoami": me, "modules": modules,
                "call": call, "subscribe": subscribe, "unsubscribe": subscribe,
                "subscriptions": subscriptions, "feed": feed, "events": feed, "cancel": cancel}
    for command, handler in builtins.items():      # added first, so modules cannot override them
        app.add_handler(CommandHandler(command, isolated("bot", handler), filters=private))
    app.add_handler(CallbackQueryHandler(isolated("bot", button), pattern=r"^([mfsuao]:|skip$)"))

    for name, other in MODULES.items():
        ui = other.uis.get("telegram")
        try:
            if isinstance(ui, BaseHandler):        # a ready-made handler
                ui.callback = isolated(name, ui.callback)
                app.add_handler(ui)
        except Exception:
            log.exception("bad telegram handler in %s", name)
    app.add_handler(MessageHandler(filters.TEXT & private, isolated("bot", route)))

    async with app:
        await app.start()
        await app.updater.start_polling()
        BOT["username"] = app.bot.username
        if await sync_commands(app, builtins):         # one-time migration from an older bot
            for row in db("SELECT DISTINCT chat_id FROM links"):
                try:
                    await app.bot.send_message(row["chat_id"], "Buttons updated.",
                                               reply_markup=persistent_keyboard(),
                                               disable_notification=True)
                except Exception:
                    log.warning("could not refresh buttons for chat %s", row["chat_id"])
        loop = asyncio.get_running_loop()

        def notify(module, title, body, format):
            """Send new posts to linked subscribers (called from any thread)."""
            rows = db("SELECT chat_id FROM links JOIN subs USING(user_id) WHERE module=?", module)
            for row in rows:
                asyncio.run_coroutine_threadsafe(
                    app.bot.send_message(
                        row["chat_id"], t("notification", module=module, title=title, body=body)[:4000]), loop)

        PUBLISH_HOOKS.append(notify)
        await asyncio.Event().wait()


def read_token():
    """TELEGRAM_BOT_TOKEN if set, otherwise "telegram" in tokens.json next to server.py."""
    if os.environ.get("TELEGRAM_BOT_TOKEN"):
        return os.environ["TELEGRAM_BOT_TOKEN"].strip()
    path = Path(__file__).resolve().parents[2] / "tokens.json"
    try:
        return json.loads(path.read_text(encoding="utf-8")).get("telegram", "").strip()
    except FileNotFoundError:
        return ""
    except Exception:
        log.error("tokens.json is not valid JSON")      # do not log its contents
        return ""


@mod.on_start
def launch():
    token = read_token()
    if not token:
        return log.warning('Telegram bot is off: no "telegram" token in tokens.json')
    # its own thread and event loop, so the web server is never blocked
    threading.Thread(target=lambda: asyncio.run(bot(token)), daemon=True).start()
