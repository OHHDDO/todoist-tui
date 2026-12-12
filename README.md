# Todoist TUI

A keyboard driven terminal client for Todoist. Manage tasks across projects, create tasks with Todoist Quick Add, and switch between list and board views. Filters run locally against your active tasks.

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

## License

Released into the public domain under [The Unlicense](LICENSE).
