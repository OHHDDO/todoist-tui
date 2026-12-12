# Todoist TUI

A keyboard driven terminal client for Todoist. Manage tasks across projects, create tasks with Todoist Quick Add, and switch between list and board views. Filters run locally against your active tasks.

## Why does it exist

I really wanted to have access to Todoist from my terminal, cause it's cool, and I was lacking some filtering features from the real app.
None of the already existing TUI's were good enough, so I made my own (and I rthink it's the best one out there).

## Previews

<img width="1365" height="767" alt="image" src="https://github.com/user-attachments/assets/3031f77c-8b97-4096-87a2-bac2081f6c6f" />
<img width="1365" height="767" alt="image" src="https://github.com/user-attachments/assets/257f2b7d-87e0-49ba-aada-522bb66288cb" />

## Requirements

- Rust and Cargo
- A Todoist account and API token

## Run

Create an API token in Todoist under **Settings → Integrations → Developer**, then run:

```sh
export TODOIST_API_TOKEN="your-token"
cargo install --path .
todo
```

The token is read from the environment and is not saved by the app. Task changes are sent to Todoist as you make them. A local cache is used when the service is unavailable.

### Keep the token between terminal sessions

Add the export below to your shell's startup file. Replace `your-token` with your Todoist API token.

For **zsh** (the default on macOS), edit `~/.zshrc`. For **bash**, edit `~/.bashrc`:

```sh
export TODOIST_API_TOKEN="your-token"
```

Save the file, then open a new terminal or reload it with `source ~/.zshrc` or `source ~/.bashrc`. After that, you can start the app with `todo` without exporting the token each time.

The token is stored as plain text in that file. Keep it private, and never commit your shell startup file or share the token. If you think it was exposed, revoke it in Todoist and create a new one.

## Controls

| Key | Action |
| --- | --- |
| `j` / `k` or arrows | Move through tasks |
| `h` / `l` or `[` / `]` | Change board column or project |
| `n` | Create a task using Todoist Quick Add |
| `a` | Add a subtask |
| `e` | Edit the selected task |
| `Space` | Complete the selected task |
| `u` | Reopen the most recently completed task |
| `d` | Delete the selected task |
| `f` | Choose or create a filter |
| `v` | Switch between list and board views |
| `Tab` | Open settings |
| `q` | Quit |

Quick Add accepts Todoist syntax for dates, projects, sections, labels, priority, and descriptions. For example: `Buy milk tomorrow #Shopping @groceries p1`.

## Filters

Use `AND`, `OR`, `NOT` (or `&`, `|`, `!`) and parentheses. Adjacent terms imply `AND`.

```text
due:week OR due:none
due:within:7d
project:Personal AND NOT label:waiting
text:invoice OR label:urgent
```

Supported terms include `due:today`, `due:tomorrow`, `due:week`, `due:overdue`, `due:none`, `due:any`, `due:YYYY-MM-DD`, `project:name`, `label:name`, `priority:1..4`, and `text:words`.

## Settings and data

Settings are stored in `.todoist-tui.json` in the current directory. Set `TODOIST_TUI_CONFIG` to choose another path. The app also stores a task cache locally; set `TODOIST_TUI_CACHE` to choose its path. Keep both files private: the cache contains task data and the settings file may contain Todoist project IDs.

Set `TODOIST_TUI_LANG` to `en` or `fr` to choose the interface language. Without it, the app uses the system locale.

## AI disclosure

The app was mostly vibecoded to be honest, cause I don't have much time and needed it quickly, but it still took me some time, and works really well.

## License

I don't care  do whatever you want. Released into the public domain under [The Unlicense](LICENSE).
