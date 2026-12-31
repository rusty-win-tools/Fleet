use super::*;
use rfd::FileDialog;

const PAGES: [(&str, &str); 8] = [
    ("\u{e80f}", "Overview"),
    ("\u{e8b7}", "Worktree"),
    ("\u{e8ab}", "Branches"),
    ("\u{e90f}", "Builds"),
    ("\u{e8f1}", "Pull requests"),
    ("\u{e768}", "Pipelines"),
    ("\u{e7b8}", "Releases"),
    ("\u{e81c}", "Activity"),
];

fn short(s: &str) -> String {
    s.chars().take(10).collect()
}
fn item_link(u: &mut Ui, text: &str, url: String) {
    u.hyperlink_to(text, url);
}
fn flag(s: &Snapshot) -> String {
    if s.error.is_some() {
        return "Unavailable".into();
    }
    let Some(d) = &s.local else {
        return "Waiting".into();
    };
    if d.conflicts > 0 {
        format!("{} conflicts", d.conflicts)
    } else if d.count > 0 {
        format!("{} changed", d.count)
    } else {
        "Clean".into()
    }
}
fn local_time(unix: i64) -> String {
    chrono::DateTime::from_timestamp(unix, 0)
        .map(|d| {
            d.with_timezone(&chrono::Local)
                .format("%b %d  %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}
fn cards(u: &mut Ui, t: ui::Palette, values: [(&str, usize); 4]) {
    u.columns(4, |cols| {
        for (col, (name, count)) in cols.iter_mut().zip(values) {
            ui::panel(col, t, |u| {
                u.add(Label::new(ui::small(t, name)).truncate());
                u.label(ui::section(count.to_string()).color(t.accent));
            });
        }
    });
}
fn row(u: &mut Ui, t: ui::Palette, values: [&str; 5], header: bool, on: bool) -> Response {
    ui::row(
        u,
        t,
        &[
            (values[0], 0.26, Align::Min),
            (values[1], 0.23, Align::Min),
            (values[2], 0.2, Align::Min),
            (values[3], 0.14, Align::Center),
            (values[4], 0.17, Align::Min),
        ],
        header,
        on,
    )
}

impl Fleet {
    pub fn draw(&mut self, ctx: &Context) {
        let t = self.shell.t;
        self.shell
            .nav(ctx, &mut self.page, &PAGES, "F5  Refresh local status");
        if self.confirm.is_none() && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F5)) {
            self.refresh();
        }
        ui::body(t).show(ctx, |u| {
            ui::header(u, PAGES[self.page].1, |u| {
                if ui::primary(u, t, "Add folder").clicked()
                    && let Some(path) = FileDialog::new().pick_folder()
                {
                    self.discover(vec![path]);
                }
                if u.button("Refresh all")
                    .on_hover_text("Read local Git status only")
                    .clicked()
                {
                    self.refresh();
                }
                let jobs = self.workers.running.len() + self.workers.pending.len();
                if jobs > 0 && u.button(format!("{jobs} jobs")).clicked() {
                    self.page = 7;
                }
            });
            if let Some(message) = &self.locked {
                u.colored_label(t.danger, message);
                if u.button("Show data folder").clicked() {
                    let _ = ui::native::reveal(&self.shell.dir);
                }
            }
            if self.page == 7 {
                self.activity(u);
                return;
            }
            if self.page == 0 {
                self.overview(u);
                return;
            }
            if self.space.repos.is_empty() {
                ui::empty(
                    u,
                    t,
                    "\u{e8b7}",
                    "Choose a working folder",
                    "Add a repository or a parent folder. Only trusted selections are remembered.",
                );
                return;
            }
            let mut current = self.selected.clone();
            u.horizontal(|u| {
                ComboBox::from_id_salt("repo")
                    .width((u.available_width() * 0.5).min(380.))
                    .selected_text(label(&current))
                    .show_ui(u, |u| {
                        for entry in &self.space.repos {
                            u.selectable_value(
                                &mut current,
                                entry.path.clone(),
                                entry.path.display().to_string(),
                            );
                        }
                    });
                if u.button("Open folder").clicked()
                    && let Err(e) = ui::native::reveal(&current)
                {
                    self.shell.notice(e.to_string());
                }
                if u.button("Refresh local").clicked() {
                    self.workers.schedule(current.clone(), Action::Scan);
                }
            });
            self.choose(current.clone());
            let path = current.as_path();
            let snapshot = self.snapshots.remove(path).unwrap_or_default();
            ScrollArea::vertical()
                .id_salt((self.page, path))
                .auto_shrink([false, false])
                .show(u, |u| {
                    if self.page == 1 {
                        self.properties(u, path);
                        if self.page == 0 {
                            return;
                        }
                    }
                    if let Some(error) = &snapshot.error {
                        u.colored_label(t.danger, error);
                        return;
                    }
                    let Some(local) = snapshot.local.as_deref() else {
                        u.label("Waiting for local status...");
                        return;
                    };
                    u.add(
                        Label::new(ui::small(
                            t,
                            format!(
                                "{}   /   {}   /   {}   /   Local at {}",
                                local.branch,
                                short(&local.oid),
                                flag(&snapshot),
                                snapshot.refreshed
                            ),
                        ))
                        .truncate(),
                    );
                    match self.page {
                        1 => self.tree(u, path, local),
                        2 => self.branches(u, path, local),
                        3 => self.builds(u, path, local, &snapshot),
                        _ => self.github(u, path, local, snapshot.remote.as_ref()),
                    }
                });
            if self.space.repos.iter().any(|e| e.path == path) {
                self.snapshots.insert(current, snapshot);
            }
        });
        self.dialog(ctx);
        self.shell.finish(ctx);
    }

    fn overview(&mut self, u: &mut Ui) {
        let t = self.shell.t;
        let data = self.snapshots.values().filter_map(|s| s.local.as_deref());
        cards(
            u,
            t,
            [
                ("Repositories", self.space.repos.len()),
                (
                    "Worktree changes",
                    data.clone().filter(|d| d.count > 0).count(),
                ),
                (
                    "Behind upstream",
                    data.clone().filter(|d| d.behind > 0).count(),
                ),
                ("Conflicts", data.filter(|d| d.conflicts > 0).count()),
            ],
        );
        u.collapsing("Discovery and refresh", |u| {
            self.dirty |= u
                .add(Slider::new(&mut self.space.depth, 0..=8).text("Folder depth"))
                .changed();
            self.dirty |= u
                .add(Slider::new(&mut self.space.slots, 1..=6).text("Concurrent repositories"))
                .changed();
            if u.add(
                Slider::new(&mut self.space.refresh_minutes, 0..=120)
                    .text("Local refresh, minutes (0 = off)"),
            )
            .changed()
            {
                self.next_refresh =
                    Instant::now() + Duration::from_secs(self.space.refresh_minutes * 60);
                self.dirty = true;
            }
        });
        if self.space.repos.is_empty() {
            ui::empty(
                u,
                t,
                "\u{e8b7}",
                "Track your repositories",
                "Drop folders or choose Add folder. Fleet finds Git worktrees and asks before saving them. Install Git for Windows to read status.",
            );
            return;
        }
        let filters = [
            "All repositories",
            "Pinned",
            "Changed",
            "Behind",
            "Conflicts",
            "Unavailable",
            "Failed build",
            "Failed CI",
        ];
        u.horizontal(|u| {
            ui::search(
                u,
                &mut self.query,
                "Filter by path, group, branch or origin",
                u.available_width() - 212.,
            );
            ComboBox::from_id_salt("status")
                .selected_text(filters[self.filter])
                .show_ui(u, |u| {
                    for (i, f) in filters.iter().enumerate() {
                        u.selectable_value(&mut self.filter, i, *f);
                    }
                });
        });
        let query = self.query.to_lowercase();
        let blank = Snapshot::default();
        let mut visible = self
            .space
            .repos
            .iter()
            .filter(|e| {
                let s = self.snapshots.get(&e.path).unwrap_or(&blank);
                let d = s.local.as_deref();
                let matched = match self.filter {
                    1 => e.pinned,
                    2 => d.is_some_and(|d| d.count > 0),
                    3 => d.is_some_and(|d| d.behind > 0),
                    4 => d.is_some_and(|d| d.conflicts > 0),
                    5 => s.error.is_some(),
                    6 => s.last_build.as_ref().is_some_and(|(ok, _)| !*ok),
                    7 => s
                        .remote
                        .as_ref()
                        .and_then(|c| c.runs.first())
                        .is_some_and(|r| matches!(r.state.as_str(), "failure" | "timed_out")),
                    _ => true,
                };
                matched
                    && (query.is_empty()
                        || e.path.to_string_lossy().to_lowercase().contains(&query)
                        || e.group.to_lowercase().contains(&query)
                        || d.is_some_and(|d| {
                            d.branch.to_lowercase().contains(&query)
                                || d.slug
                                    .as_ref()
                                    .is_some_and(|s| s.to_lowercase().contains(&query))
                        }))
            })
            .collect::<Vec<_>>();
        visible.sort_by_cached_key(|e| {
            (
                !e.pinned,
                e.group.to_lowercase(),
                label(&e.path).to_lowercase(),
            )
        });
        u.horizontal_wrapped(|u| {
            u.label(ui::small(t, format!("{} visible", visible.len())));
            if !visible.is_empty() && u.button("Fetch visible").clicked() {
                self.confirm = Some(Confirm::Run(
                    visible
                        .iter()
                        .map(|e| Task {
                            dir: e.path.clone(),
                            action: Action::Fetch,
                        })
                        .collect(),
                ));
            }
            if u.button("Check GitHub for visible").clicked() {
                let tasks = visible
                    .iter()
                    .filter_map(|e| {
                        let slug = self.snapshots.get(&e.path)?.local.as_ref()?.slug.as_ref()?;
                        Some(Task {
                            dir: e.path.clone(),
                            action: Action::Cloud(slug.clone()),
                        })
                    })
                    .collect::<Vec<_>>();
                if tasks.is_empty() {
                    self.shell
                        .notice("No loaded github.com origins match this filter.");
                } else {
                    self.confirm = Some(Confirm::Run(tasks));
                }
            }
        });
        row(
            u,
            t,
            ["Repository", "Branch", "Worktree", "+ / -", "Latest CI"],
            true,
            false,
        );
        let mut chosen = None;
        ScrollArea::vertical()
            .auto_shrink([false, false])
            .show_rows(u, ui::ROW, visible.len(), |u, range| {
                for &entry in &visible[range] {
                    let p = &entry.path;
                    let s = self.snapshots.get(p).unwrap_or(&blank);
                    let data = s.local.as_deref();
                    let name = format!("{}{}", if entry.pinned { "* " } else { "" }, label(p));
                    let counts = data
                        .filter(|d| !d.upstream.is_empty())
                        .map_or_else(|| "-".to_owned(), |d| format!("{} / {}", d.ahead, d.behind));
                    let run = s.remote.as_ref().map_or("-", |c| {
                        c.runs.first().map_or(
                            if c.errors.is_empty() {
                                "No runs"
                            } else {
                                "Error"
                            },
                            |r| r.state.as_str(),
                        )
                    });
                    let state = if self.workers.busy(p) {
                        "Working...".to_string()
                    } else {
                        flag(s)
                    };
                    let hint = format!(
                        "{}\n{}\n{}",
                        p.display(),
                        entry.group,
                        s.error.as_deref().unwrap_or(&s.refreshed)
                    );
                    if row(
                        u,
                        t,
                        [
                            &name,
                            data.map_or("-", |d| d.branch.as_str()),
                            &state,
                            &counts,
                            run,
                        ],
                        false,
                        p == &self.selected,
                    )
                    .on_hover_text(hint)
                    .clicked()
                    {
                        chosen = Some(p.clone());
                    }
                }
            });
        if let Some(path) = chosen {
            self.choose(path);
            self.page = 1;
        }
    }

    fn properties(&mut self, u: &mut Ui, path: &Path) {
        let Some(i) = self.space.repos.iter().position(|e| e.path == path) else {
            return;
        };
        u.add(Label::new(ui::small(self.shell.t, path.display().to_string())).truncate())
            .on_hover_text(path.display().to_string());
        u.horizontal_wrapped(|u| {
            let e = &mut self.space.repos[i];
            self.dirty |= u.checkbox(&mut e.pinned, "Pin").changed();
            self.dirty |= u
                .add(
                    TextEdit::singleline(&mut e.group)
                        .hint_text("Group")
                        .char_limit(48)
                        .desired_width(170.),
                )
                .changed();
            if u.add_enabled(!self.workers.busy(path), Button::new("Forget folder"))
                .on_hover_text("Remove from Fleet without deleting files")
                .clicked()
            {
                self.space.repos.remove(i);
                self.drafts.remove(path);
                self.choose(
                    self.space
                        .repos
                        .first()
                        .map(|e| e.path.clone())
                        .unwrap_or_default(),
                );
                self.page = 0;
                self.dirty = true;
            }
        });
    }
    fn tree(&mut self, u: &mut Ui, path: &Path, d: &repo::Local) {
        let t = self.shell.t;
        ui::panel(u, t, |u| {
            ui::property(
                u,
                t,
                "Upstream",
                if d.upstream.is_empty() {
                    "Not tracked"
                } else {
                    &d.upstream
                },
            );
            ui::property(
                u,
                t,
                "Ahead / behind",
                &format!("{} / {}", d.ahead, d.behind),
            );
            ui::property(u, t, "Revision", &d.oid);
            u.horizontal_wrapped(|u| {
                if u.button("Fetch origin").clicked() {
                    self.review(path, Action::Fetch);
                }
                if u.button("Branches").clicked() {
                    self.page = 2;
                }
                if let Some(slug) = &d.slug {
                    item_link(u, slug, format!("https://github.com/{slug}"));
                }
            });
        });
        if d.count > 0 {
            u.label(ui::section(format!("Changed paths  /  {}", d.count)));
            u.label(ui::small(
                t,
                "Index, worktree   /   ?? untracked   U unresolved   M modified   D deleted",
            ));
            for (status, name) in &d.files {
                if ui::row(
                    u,
                    t,
                    &[(status, 0.12, Align::Min), (name, 0.88, Align::Min)],
                    false,
                    false,
                )
                .on_hover_text("Copy relative path")
                .clicked()
                {
                    u.ctx().copy_text(name.clone());
                }
            }
            if d.count > d.files.len() {
                u.label("Showing the first 2,000 changes.");
            }
        }
        u.label(ui::section("Recent commits"));
        if d.commits.is_empty() {
            u.label("No commits yet.");
        }
        for (oid, who, subject) in &d.commits {
            if ui::item(
                u,
                t,
                subject,
                &format!("{}   /   {}", short(oid), who),
                false,
            )
            .on_hover_text("Show commit details in Activity")
            .clicked()
            {
                self.workers.schedule(path.into(), Action::Log(oid.clone()));
                self.page = 7;
            }
        }
    }
    fn branches(&mut self, u: &mut Ui, path: &Path, d: &repo::Local) {
        let t = self.shell.t;
        if d.count != 0 {
            u.colored_label(
                t.warning,
                "Commit or stash changes before switching branches.",
            );
        }
        u.horizontal(|u| {
            u.add(
                TextEdit::singleline(&mut self.branch)
                    .hint_text("feature/branch-name")
                    .char_limit(220),
            );
            if u.add_enabled(
                d.count == 0 && !self.branch.is_empty(),
                Button::new("Create and switch"),
            )
            .clicked()
            {
                self.review(
                    path,
                    Action::Switch {
                        branch: self.branch.clone(),
                        create: true,
                        head: d.oid.clone(),
                    },
                );
            }
        });
        u.label(ui::section("Local branches"));
        for b in &d.branches {
            let active = d.branch == b.name;
            if ui::item(
                u,
                t,
                &b.name,
                &format!("{}    {}", b.upstream, b.tip),
                active,
            )
            .on_hover_text(if active {
                "Current branch"
            } else {
                "Review branch switch"
            })
            .clicked()
                && !active
                && d.count == 0
            {
                self.review(
                    path,
                    Action::Switch {
                        branch: b.name.clone(),
                        create: false,
                        head: d.oid.clone(),
                    },
                );
            }
        }
    }
    fn builds(&mut self, u: &mut Ui, path: &Path, d: &repo::Local, s: &Snapshot) {
        let t = self.shell.t;
        if let Some((ok, cmd)) = &s.last_build {
            u.colored_label(
                if *ok { t.accent } else { t.danger },
                format!(
                    "Last task: {cmd}   /   {}",
                    if *ok { "Passed" } else { "Failed" }
                ),
            );
        }
        if d.builds.is_empty() {
            ui::empty(
                u,
                t,
                "\u{e90f}",
                "No recognized build at this root",
                "Fleet detects Cargo, Go, .NET solutions and projects, and npm build and test scripts.",
            );
        }
        for &b in &d.builds {
            ui::panel(u, t, |u| {
                u.horizontal_wrapped(|u| {
                    if u.button("Review").clicked() {
                        self.review(path, Action::Build(b, d.oid.clone()));
                    }
                    u.monospace(b.label());
                });
            });
        }
        u.label(ui::small(t,"Builds use your installed tools and current working files. Results and cancellation are in Activity."));
        if u.button("Show activity").clicked() {
            self.page = 7;
        }
    }
    fn github(&mut self, u: &mut Ui, path: &Path, d: &repo::Local, cloud: Option<&github::Cloud>) {
        let t = self.shell.t;
        let Some(slug) = &d.slug else {
            ui::empty(
                u,
                t,
                "\u{e774}",
                "GitHub origin required",
                "Add github.com as the origin using HTTPS or SSH, then refresh local status.",
            );
            return;
        };
        let url = format!("https://github.com/{slug}");
        u.horizontal_wrapped(|u| {
            if ui::primary(u, t, "Check GitHub").clicked() {
                self.workers
                    .schedule(path.into(), Action::Cloud(slug.clone()));
            }
            let tab = match self.page {
                4 => "pulls",
                5 => "actions",
                _ => "releases",
            };
            item_link(u, slug, format!("{url}/{tab}"));
            if let Some(c) = cloud {
                u.label(ui::small(t, format!("Checked {}", local_time(c.at))));
            }
        });
        let Some(c) = cloud else {
            u.label("Use Check GitHub to read pull requests, CI runs and releases with your signed-in GitHub CLI account.");
            return;
        };
        for error in &c.errors {
            u.colored_label(t.warning, error);
        }
        match self.page {
            4 => {
                u.label(ui::section(format!(
                    "Open pull requests   /   {}",
                    c.reviews.len()
                )));
                for pr in &c.reviews {
                    ui::panel(u, t, |u| {
                        item_link(
                            u,
                            &format!("#{}   {}", pr.number, pr.title),
                            format!("{url}/pull/{}", pr.number),
                        );
                        u.label(ui::small(
                            t,
                            format!("{}  ->  {}", pr.head_ref_name, pr.base_ref_name),
                        ));
                        let status = if pr.is_draft {
                            "Draft"
                        } else {
                            pr.review_decision
                                .as_deref()
                                .filter(|s| !s.is_empty())
                                .unwrap_or("No review decision")
                        };
                        ui::badge(u, t, status);
                    });
                }
            }
            5 => {
                u.label(ui::section(format!(
                    "Latest workflow runs   /   {}",
                    c.runs.len()
                )));
                for run in &c.runs {
                    ui::panel(u, t, |u| {
                        u.horizontal_wrapped(|u| {
                            ui::badge(u, t, &run.state);
                            item_link(u, &run.name, format!("{url}/actions/runs/{}", run.id));
                            if run.can_retry() && u.button("Retry failed jobs").clicked() {
                                self.review(path, Action::Retry(slug.clone(), run.id));
                            }
                        });
                        u.label(ui::small(
                            t,
                            format!("{}   /   {}   /   {}", run.branch, run.event, run.created),
                        ));
                    });
                }
            }
            _ => {
                u.collapsing("Create a draft from the current revision", |u| {
                    let draft = self.drafts.entry(path.to_path_buf()).or_default();
                    u.add(
                        TextEdit::singleline(&mut draft.tag)
                            .hint_text("v1.0.0")
                            .char_limit(80),
                    );
                    u.add(
                        TextEdit::singleline(&mut draft.title)
                            .hint_text("Release title")
                            .desired_width(f32::INFINITY),
                    );
                    u.add(
                        TextEdit::multiline(&mut draft.notes)
                            .hint_text("Release notes")
                            .desired_rows(5)
                            .desired_width(f32::INFINITY),
                    );
                    let problem = if d.count > 0 || d.oid.len() != 40 {
                        Some("A clean, committed worktree is required.".into())
                    } else if !c.errors.is_empty() {
                        Some("Refresh GitHub successfully first.".into())
                    } else if c.releases.iter().any(|r| r.tag == draft.tag) {
                        Some("This version already has a release.".into())
                    } else if let Err(e) = github::check_tag(&draft.tag) {
                        Some(e.to_string())
                    } else if draft.title.trim().is_empty()
                        || draft.title.len() > 200
                        || draft.notes.len() > 8000
                    {
                        Some("Enter a title up to 200 bytes and notes up to 8,000 bytes.".into())
                    } else {
                        None
                    };
                    if let Some(reason) = problem {
                        u.label(ui::small(t, reason));
                    } else if u.button("Review draft").clicked() {
                        let action = Action::Draft {
                            slug: slug.clone(),
                            head: d.oid.clone(),
                            tag: draft.tag.clone(),
                            title: draft.title.clone(),
                            body: draft.notes.clone(),
                        };
                        self.review(path, action);
                    }
                });
                u.label(ui::section(format!(
                    "Recent releases   /   {}",
                    c.releases.len()
                )));
                for r in &c.releases {
                    ui::panel(u, t, |u| {
                        u.horizontal_wrapped(|u| {
                            ui::badge(
                                u,
                                t,
                                if r.draft {
                                    "Draft"
                                } else if r.prerelease {
                                    "Pre-release"
                                } else {
                                    "Published"
                                },
                            );
                            let target = if r.url.starts_with(&format!("{url}/releases/")) {
                                r.url.clone()
                            } else {
                                format!("{url}/releases")
                            };
                            item_link(u, &format!("{}   {}", r.tag, r.title), target);
                        });
                        u.label(ui::small(
                            t,
                            format!("{}   /   {} assets", r.date, r.files.len()),
                        ));
                        if !r.files.is_empty() {
                            u.label(r.files.join("   /   "));
                        }
                    });
                }
            }
        }
    }
    fn activity(&mut self, u: &mut Ui) {
        let t = self.shell.t;
        u.horizontal_wrapped(|u| {
            u.label(format!(
                "{} running   /   {} queued",
                self.workers.running.len(),
                self.workers.pending.len()
            ));
            if u.button("Cancel all").clicked() {
                self.workers.cancel();
            }
            if u.button("Clear log").clicked() {
                self.log.clear();
                self.record = 0;
            }
        });
        ScrollArea::vertical()
            .id_salt("jobs")
            .max_height((u.available_height() * 0.42).max(100.))
            .auto_shrink([false, true])
            .show(u, |u| {
                for w in &self.workers.running {
                    u.horizontal(|u| {
                        if u.button("Stop").clicked() {
                            w.cancel();
                        }
                        u.add(
                            Label::new(format!(
                                "{}   /   {}   /   {}s",
                                label(&w.task.dir),
                                w.task.action.label(),
                                w.started.elapsed().as_secs()
                            ))
                            .truncate(),
                        );
                    });
                }
                let mut remove = None;
                for (i, task) in self.workers.pending.iter().enumerate() {
                    u.horizontal(|u| {
                        if u.button("Remove").clicked() {
                            remove = Some(i);
                        }
                        u.add(
                            Label::new(format!(
                                "Queued   /   {}   /   {}",
                                label(&task.dir),
                                task.action.label()
                            ))
                            .truncate(),
                        );
                    });
                }
                if let Some(i) = remove {
                    self.workers.pending.remove(i);
                }
                for (i, r) in self.log.iter().enumerate() {
                    let title = format!(
                        "{}    {}",
                        if r.ok { "OK" } else { "Failed" },
                        label(&r.path)
                    );
                    if ui::item(u, t, &title, &r.title, i == self.record).clicked() {
                        self.record = i;
                    }
                }
            });
        if let Some(r) = self.log.get(self.record) {
            u.horizontal(|u| {
                if u.button("Copy output").clicked() {
                    u.ctx().copy_text(r.text.clone());
                }
                u.add(Label::new(ui::small(t, r.path.display().to_string())).truncate());
            });
            ScrollArea::both()
                .id_salt(("output", &r.title, &r.path))
                .auto_shrink([false, false])
                .show(u, |u| {
                    u.monospace(&r.text);
                });
        } else if self.workers.running.is_empty() && self.workers.pending.is_empty() {
            ui::empty(
                u,
                t,
                "\u{e81c}",
                "No activity yet",
                "Build output, commit details, remote actions and errors stay here for this session.",
            );
        }
    }
    fn dialog(&mut self, ctx: &Context) {
        let Some(confirm) = self.confirm.take() else {
            return;
        };
        let t = self.shell.t;
        let mut proceed = false;
        let trust = matches!(confirm, Confirm::Trust(_));
        let close = ui::dialog(
            ctx,
            t,
            if trust {
                "Trust these repositories?"
            } else {
                "Review action"
            },
            |u| {
                match &confirm {
                    Confirm::Trust(_) => {
                        u.label("Only add repositories you trust. Git can use project filters. Fleet remembers these paths and reads local status at startup.");
                    }
                    Confirm::Run(tasks) => {
                        u.label(match &tasks[0].action{
                        Action::Build(..)=>"Build and test scripts run with your account and can change files. Only run projects you trust.",
                        Action::Fetch=>"Contact origin and update remote references without merging or pulling.",
                        Action::Switch{..}=>"Check out this branch in the working folder. Dirty or changed revisions are refused.",
                        Action::Retry(..)=>"Ask GitHub Actions to rerun failed PR checks. This can consume Actions minutes.",
                        Action::Draft{..}=>"Save the notes on GitHub as a draft only. This does not publish a release or push your branch.",
                        _=>"Read GitHub checks, releases and pull requests for the selected origins."
                    });
                    }
                }
                ScrollArea::vertical()
                    .max_height(ctx.content_rect().height() * 0.42)
                    .show(u, |u| match &confirm {
                        Confirm::Trust(paths) => {
                            for p in paths {
                                u.label(p.display().to_string());
                            }
                        }
                        Confirm::Run(tasks) => {
                            for task in tasks {
                                u.label(ui::section(task.action.label()));
                                u.label(task.dir.display().to_string());
                                match &task.action {
                                    Action::Draft {
                                        slug,
                                        head,
                                        title,
                                        body,
                                        ..
                                    } => {
                                        u.label(format!("{slug}   /   {head}"));
                                        u.strong(title);
                                        u.label(body);
                                    }
                                    Action::Build(_, head) | Action::Switch { head, .. } => {
                                        u.label(ui::small(t, head));
                                    }
                                    Action::Retry(slug, _) => {
                                        u.label(slug);
                                    }
                                    _ => {}
                                }
                            }
                        }
                    });
                u.horizontal(|u| {
                    proceed = ui::primary(u, t, if trust { "Trust and add" } else { "Run now" })
                        .clicked();
                    u.button("Cancel").clicked() || proceed
                })
                .inner
            },
        );
        if !close {
            self.confirm = Some(confirm);
            return;
        }
        if !proceed {
            return;
        }
        match confirm {
            Confirm::Trust(paths) => match self.space.add(paths) {
                Ok(new) => {
                    if let Some(first) = new.first() {
                        self.choose(first.clone());
                        self.dirty = true;
                    }
                    self.shell
                        .notice(format!("{} repositories added.", new.len()));
                    for path in new {
                        self.workers.schedule(path, Action::Scan);
                    }
                }
                Err(e) => self.shell.notice(e.to_string()),
            },
            Confirm::Run(tasks) => {
                for task in tasks {
                    self.workers.schedule(task.dir, task.action);
                }
                self.page = 7;
            }
        }
    }
}
