# Writing modules

Create `modules/hello.py` and restart the server.

```python
from server import Module

mod = Module("Says hello")

@mod.default
def greet(who: str = "world"):
    return {"reply": f"Hello {who}"}
```

The file must define `mod`. A module that fails to load is logged and skipped. Modules are trusted code: they run inside the server.

## Functions

- `@mod.command` exposes a function to the site and bot.
- `@mod.default` does the same, and runs when a user types only the module name.

Parameters become form fields and bot questions. Annotate with `str`, `int`, `float` or `bool`. A parameter with a default is optional. Functions can be `def` or `async def`.

## Return values

| Return | Bot shows |
|---|---|
| `"text"` | the text |
| `{"reply": "text"}` | the text |
| `{"title": "...", "body": "..."}` | title and body |
| `{"mode": "output-dependent", "outputs": {"telegram": {...}, "site": {...}}}` | the Telegram part |
| `Ask("question", next_function)` | the question, then sends the answer to `next_function(text)` |

`Ask` works in Telegram and on the site. Import it with `from server import Ask`.

## State and events

```python
mod.set("lamp.on", True)            # any JSON value
mod.get("lamp.on", False)

@mod.on_variable("lamp.on")         # "*" watches everything
def changed(name, value):
    mod.publish("Lamp", f"Now {value}")

@mod.on_start
def setup(): ...

@mod.every(60)                      # seconds
def tick(): ...
```

`publish` adds a feed post, replacing this module's post with the same title, and notifies linked subscribers. Variables are shared by all modules, so prefix names with your module's name. Chains of triggers stop after 5 levels.

## Custom interfaces

```python
from html import escape

@mod.ui("site")                     # served at /outputs/<module>/
def page():
    return f"<h1>{escape(str(mod.get('lamp.on')))}</h1>"

@mod.ui("telegram")                 # used for "/<module>" and other words after it
async def chat(update, context):
    await update.message.reply_text("Hi")
```

A `python-telegram-bot` handler object also works: `mod.ui("telegram")(handler)`. Escape user text in HTML.

## Limits

- Each module has 4 worker threads. Commands time out after 20 seconds, but the thread keeps running until the function returns.
- Telegram handlers share one event loop: use `await asyncio.sleep`, never `time.sleep`.
- Custom Telegram handlers do not require login.

## HTML results

Return `{"html": "<b>Hi</b>"}` and the site shows it in that function's box, **replacing** the previous result. Scripts inside it do not run. Escape user text. `publish(..., format="html")` posts HTML, replacing the post with the same title.

## Free text and the caller

`@mod.text` receives everything typed after the module name, as a list of words. Use it for your own syntax; see `modules/reserve`.

`from server import CALLER` then `CALLER.get()` gives the user running a command (`id`, `username`, `admin`), or `None`. Read it in the command itself, not later in a timer.

## Widgets

A widget is a box on the site's home page. Create it in `on_start`, and call `mod.widget` again to replace it.

```python
@mod.on_start
def setup():
    mod.widget("Lamp", "<b>off</b>")
```

Each module has one widget, visible to every logged-in user. Escape user text. It is rebuilt on restart, so draw it from saved variables.
