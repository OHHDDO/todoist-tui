use crate::model::{Due, Page, Project, Section, Task};
use anyhow::{Context, Result, bail};
use chrono::{Duration, Local, TimeZone};
use reqwest::blocking::Client;
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;

const API: &str = "https://api.todoist.com/api/v1";

#[derive(Deserialize)]
struct CompletedPage {
    #[serde(default)]
    items: Vec<CompletedTask>,
    next_cursor: Option<String>,
}

#[derive(Deserialize)]
struct CompletedTask {
    completed_at: Option<String>,
    id: String,
    content: String,
    #[serde(default)]
    description: String,
    project_id: String,
    #[serde(default)]
    section_id: Option<String>,
    #[serde(default)]
    parent_id: Option<String>,
    #[serde(default)]
    labels: Vec<String>,
    #[serde(default = "default_priority")]
    priority: u8,
    due: Option<Due>,
}

fn default_priority() -> u8 {
    1
}

#[derive(Clone)]
pub struct Todoist {
    client: Client,
    token: String,
}

impl Todoist {
    pub fn new(token: String) -> Result<Self> {
        let client = Client::builder().user_agent("todoist-tui/0.1").build()?;
        Ok(Self { client, token })
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::blocking::RequestBuilder {
        self.client
            .request(method, format!("{API}{path}"))
            .bearer_auth(&self.token)
    }

    pub fn tasks(&self) -> Result<Vec<Task>> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut req = self
                .request(reqwest::Method::GET, "/tasks")
                .query(&[("limit", "200")]);
            if let Some(c) = &cursor {
                req = req.query(&[("cursor", c)]);
            }
            let page: Page<Task> = req.send()?.error_for_status()?.json()?;
            all.extend(page.results);
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        Ok(all)
    }

    pub fn projects(&self) -> Result<Vec<Project>> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut req = self
                .request(reqwest::Method::GET, "/projects")
                .query(&[("limit", "200")]);
            if let Some(c) = &cursor {
                req = req.query(&[("cursor", c)]);
            }
            let page: Page<Project> = req.send()?.error_for_status()?.json()?;
            all.extend(page.results);
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        Ok(all)
    }

    pub fn sections(&self) -> Result<Vec<Section>> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut req = self
                .request(reqwest::Method::GET, "/sections")
                .query(&[("limit", "200")]);
            if let Some(c) = &cursor {
                req = req.query(&[("cursor", c)]);
            }
            let page: Page<Section> = req.send()?.error_for_status()?.json()?;
            all.extend(page.results);
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        Ok(all)
    }

    /// Completion counts by the user's local calendar date, covering the last 30 days.
    pub fn recent_completions(&self) -> Result<HashMap<chrono::NaiveDate, Vec<u8>>> {
        let now = Local::now();
        let today = now.date_naive();
        let from_date = today - Duration::days(30);
        let since = Local
            .from_local_datetime(&from_date.and_hms_opt(0, 0, 0).unwrap())
            .single()
            .unwrap()
            .to_rfc3339();
        let until = Local
            .from_local_datetime(&today.succ_opt().unwrap().and_hms_opt(0, 0, 0).unwrap())
            .single()
            .unwrap()
            .to_rfc3339();
        let mut counts = HashMap::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut req = self
                .request(reqwest::Method::GET, "/tasks/completed/by_completion_date")
                .query(&[
                    ("since", since.as_str()),
                    ("until", until.as_str()),
                    ("limit", "200"),
                ]);
            if let Some(c) = &cursor {
                req = req.query(&[("cursor", c)]);
            }
            let page: CompletedPage = req.send()?.error_for_status()?.json()?;
            for task in page.items {
                if let Some(date) = task
                    .completed_at
                    .and_then(|at| chrono::DateTime::parse_from_rfc3339(&at).ok())
                    .map(|at| at.with_timezone(&Local).date_naive())
                {
                    counts
                        .entry(date)
                        .or_insert_with(Vec::new)
                        .push(task.priority.clamp(1, 4));
                }
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        Ok(counts)
    }

    /// Fetch the most recently completed task, searching backwards in the
    /// API's maximum three-month date windows until a completion is found.
    pub fn latest_completed_task(&self) -> Result<Option<Task>> {
        let mut until = chrono::Utc::now();
        loop {
            let since = until - Duration::days(89);
            let since_text = since.to_rfc3339();
            let until_text = until.to_rfc3339();
            let mut cursor: Option<String> = None;
            let mut latest: Option<(chrono::DateTime<chrono::FixedOffset>, Task)> = None;
            loop {
                let mut req = self
                    .request(reqwest::Method::GET, "/tasks/completed/by_completion_date")
                    .query(&[
                        ("since", since_text.as_str()),
                        ("until", until_text.as_str()),
                        ("limit", "200"),
                    ]);
                if let Some(c) = &cursor {
                    req = req.query(&[("cursor", c)]);
                }
                let page: CompletedPage = req.send()?.error_for_status()?.json()?;
                for item in page.items {
                    let completed_at = item
                        .completed_at
                        .as_deref()
                        .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok());
                    let task = Task {
                        id: item.id,
                        content: item.content,
                        description: item.description,
                        project_id: item.project_id,
                        section_id: item.section_id,
                        parent_id: item.parent_id,
                        labels: item.labels,
                        priority: item.priority,
                        due: item.due,
                    };
                    if let Some(completed_at) = completed_at
                        && latest.as_ref().is_none_or(|(date, _)| completed_at > *date)
                    {
                        latest = Some((completed_at, task));
                    }
                }
                cursor = page.next_cursor;
                if cursor.is_none() {
                    break;
                }
            }
            if let Some((_, task)) = latest {
                return Ok(Some(task));
            }
            if since.timestamp() <= 0 {
                return Ok(None);
            }
            until = since;
        }
    }

    pub fn create(
        &self,
        content: &str,
        description: &str,
        due: &str,
        project: &str,
        priority: u8,
        labels: &str,
        parent_id: Option<&str>,
        deadline: &str,
        section: Option<&str>,
        duration_minutes: Option<u64>,
        assignee_id: Option<&str>,
        due_lang: &str,
    ) -> Result<Task> {
        let mut body = json!({"content": content, "priority": priority, "labels": labels.split(',').map(str::trim).filter(|s| !s.is_empty()).collect::<Vec<_>>()});
        if !description.is_empty() {
            body["description"] = json!(description);
        }
        if !due.is_empty() {
            body["due_string"] = json!(due);
            body["due_lang"] = json!(due_lang);
        }
        if !deadline.is_empty() {
            body["deadline_date"] = json!(deadline);
        }
        if let Some(section) = section {
            body["section_id"] = json!(section);
        }
        if let Some(minutes) = duration_minutes {
            body["duration"] = json!(minutes);
            body["duration_unit"] = json!("minute");
        }
        if let Some(assignee_id) = assignee_id {
            body["assignee_id"] = json!(assignee_id);
        }
        if !project.is_empty() {
            body["project_id"] = json!(project);
        }
        if let Some(parent_id) = parent_id {
            body["parent_id"] = json!(parent_id);
        }
        Ok(self
            .request(reqwest::Method::POST, "/tasks")
            .json(&body)
            .send()?
            .error_for_status()?
            .json()?)
    }

    /// Create a task through Todoist's Quick Add parser, which understands the
    /// same inline date, project, label, priority, and description syntax as
    /// the official clients.
    pub fn quick_create(&self, text: &str) -> Result<Task> {
        let response = self
            .request(reqwest::Method::POST, "/tasks/quick")
            .json(&json!({"text": text}))
            .send()?;
        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().unwrap_or_default();
            bail!("Todoist returned {status}: {body}");
        }
        Ok(response.json()?)
    }

    pub fn update(&self, task: &Task) -> Result<Task> {
        // Todoist's natural language parser accepts "no date" to clear an existing due date.
        let due = task
            .due
            .as_ref()
            .map(|d| d.string.as_str())
            .unwrap_or("no date");
        let body = json!({"content": task.content, "description": task.description, "priority": task.priority, "labels": task.labels, "due_string": due, "section_id": task.section_id});
        Ok(self
            .request(reqwest::Method::POST, &format!("/tasks/{}", task.id))
            .json(&body)
            .send()?
            .error_for_status()?
            .json()?)
    }

    pub fn close(&self, id: &str) -> Result<()> {
        let r = self
            .request(reqwest::Method::POST, &format!("/tasks/{id}/close"))
            .send()?;
        if !r.status().is_success() {
            bail!("{}", r.text().unwrap_or_default());
        }
        Ok(())
    }

    pub fn reopen(&self, id: &str) -> Result<()> {
        self.request(reqwest::Method::POST, &format!("/tasks/{id}/reopen"))
            .send()?
            .error_for_status()
            .context("reopening task")?;
        Ok(())
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        self.request(reqwest::Method::DELETE, &format!("/tasks/{id}"))
            .send()?
            .error_for_status()
            .context("deleting task")?;
        Ok(())
    }
}
