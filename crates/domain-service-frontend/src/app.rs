//! The single page: a base name, the suffixes to search, and a results table
//! whose sorting never calls the server again.
//!
//! The suffix pool arrives once from `GET /api/tlds`. The two log-scale
//! sliders narrow what the "gTLDs" panel offers, but never remove a suffix
//! that is already selected: clicking a selected pill or chip toggles it off.
//! Only the selection is stored, and only after the cookie banner is accepted.

use std::collections::HashSet;

use gloo_timers::future::TimeoutFuture;
use leptos::prelude::*;
use leptos::task::spawn_local;
use porkbun_core::{DomainStatus, Price, PriceSource, SortMode, sort_results};

use crate::api;
use crate::cookie;
use crate::model::{JobView, LimitsView, TldPrice};

/// The suffixes a first visit searches.
const DEFAULT_TLDS: [&str; 3] = ["com", "net", "org"];

/// Slider positions run from 0 to this, mapped logarithmically onto prices.
const SLIDER_STEPS: u16 = 1_000;

/// How many bars each histogram draws.
const HISTOGRAM_BARS: usize = 40;

/// The parameters of the last submitted search, for the share link.
#[derive(Debug, Clone)]
struct SearchQuery {
    base: String,
    tlds: Vec<String>,
    first_pos: u16,
    renew_pos: u16,
}

/// One queue's meter.
struct Meter {
    label: &'static str,
    waiting: u64,
    in_flight: u64,
    used: u32,
    limit: u32,
    unit: String,
    window_seconds: u64,
    reset_seconds: u64,
    fill_percent: f64,
    level: &'static str,
}

impl Meter {
    fn numbers(&self) -> String {
        let reset = if self.reset_seconds > 0 {
            format!(" · frees in {}s", self.reset_seconds)
        } else {
            String::new()
        };
        format!(
            "{} waiting · {} on the wire · {} / {} {} / {}s{}",
            self.waiting,
            self.in_flight,
            self.used,
            self.limit,
            self.unit,
            self.window_seconds,
            reset
        )
    }
}

/// The mount point of the page.
#[component]
pub fn App() -> impl IntoView {
    let stored = cookie::read_selection();
    let stored_filter = cookie::read_filter();
    let (consent, set_consent) = signal(stored.is_some() || stored_filter.is_some());
    let (selected, set_selected) = signal(stored.unwrap_or_else(default_selection));
    let (base, set_base) = signal(String::new());
    let (job, set_job) = signal(None::<JobView>);
    let (error, set_error) = signal(None::<String>);
    let (loading, set_loading) = signal(false);
    let (sort, set_sort) = signal(SortMode::default());
    let (pool, set_pool) = signal(Vec::<TldPrice>::new());
    let (filter_open, set_filter_open) = signal(false);
    let (first_pos, set_first_pos) =
        signal(stored_filter.map_or(SLIDER_STEPS, |filter| filter.first.min(SLIDER_STEPS)));
    let (renew_pos, set_renew_pos) =
        signal(stored_filter.map_or(SLIDER_STEPS, |filter| filter.renew.min(SLIDER_STEPS)));
    let (last_query, set_last_query) = signal(None::<SearchQuery>);
    let (share_open, set_share_open) = signal(false);
    let (share_loading, set_share_loading) = signal(false);
    let (share_url, set_share_url) = signal(String::new());
    let (share_error, set_share_error) = signal(None::<String>);
    let (copied, set_copied) = signal(false);
    let (limits, set_limits) = signal(None::<LimitsView>);

    let escape = window_event_listener(leptos::ev::keydown, move |event| {
        if event.key() == "Escape" && share_open.get_untracked() {
            set_share_open.set(false);
        }
    });
    on_cleanup(move || escape.remove());

    spawn_local(async move {
        loop {
            if let Ok(view) = api::limits().await {
                set_limits.set(Some(view));
            }
            TimeoutFuture::new(1_500).await;
        }
    });

    let save_filter = move || {
        if consent.get_untracked() {
            cookie::write_filter(first_pos.get_untracked(), renew_pos.get_untracked());
        }
    };

    spawn_local(async move {
        if let Ok(entries) = api::tlds().await {
            let known: HashSet<String> = entries.iter().map(|entry| entry.tld.clone()).collect();
            let mut kept: Vec<String> = selected
                .get_untracked()
                .into_iter()
                .filter(|tld| known.contains(tld))
                .collect();
            if kept.is_empty() {
                kept = default_selection();
            }
            kept.retain(|tld| known.contains(tld));
            set_selected.set(kept);
            set_pool.set(entries);
        }
    });

    // The price range each slider spans, from the pool itself.
    let first_range = Memo::new(move |_| {
        let cents: Vec<u64> = pool
            .get()
            .iter()
            .filter_map(TldPrice::registration_cents)
            .collect();
        range(&cents)
    });
    let renew_range = Memo::new(move |_| {
        let cents: Vec<u64> = pool
            .get()
            .iter()
            .filter_map(TldPrice::renewal_cents)
            .collect();
        range(&cents)
    });

    // The slider snaps to the prices that actually occur in the pool. Several
    // suffixes at the same price share one point.
    let first_points = Memo::new(move |_| {
        sticky_points(
            pool.get().iter().filter_map(TldPrice::registration_cents),
            first_range.get(),
        )
    });
    let renew_points = Memo::new(move |_| {
        sticky_points(
            pool.get().iter().filter_map(TldPrice::renewal_cents),
            renew_range.get(),
        )
    });

    let first_limit = Memo::new(move |_| {
        let (min, max) = first_range.get();
        price_at(first_pos.get(), min, max)
    });
    let renew_limit = Memo::new(move |_| {
        let (min, max) = renew_range.get();
        price_at(renew_pos.get(), min, max)
    });

    // The histogram shows the cumulative count caught by the slider at each
    // position, with a logarithmic height so one $2,575 suffix cannot flatten
    // the hundreds below $50.
    let first_histogram = Memo::new(move |_| {
        let entries: Vec<Option<u64>> = pool
            .get()
            .iter()
            .map(TldPrice::registration_cents)
            .collect();
        histogram(&entries, first_range.get())
    });
    let renew_histogram = Memo::new(move |_| {
        let entries: Vec<Option<u64>> = pool.get().iter().map(TldPrice::renewal_cents).collect();
        histogram(&entries, renew_range.get())
    });

    // What the "gTLDs" panel offers at the current slider positions.
    let filtered = Memo::new(move |_| {
        let first = first_limit.get();
        let renew = renew_limit.get();
        let first_max = first_pos.get() >= SLIDER_STEPS;
        let renew_max = renew_pos.get() >= SLIDER_STEPS;
        pool.get()
            .into_iter()
            .filter(|entry| {
                within(entry.registration_cents(), first, first_max)
                    && within(entry.renewal_cents(), renew, renew_max)
            })
            .collect::<Vec<_>>()
    });

    // The selected suffixes that survive both sliders. Their price bars are
    // painted gold in the histograms, so a selection can be found again after
    // the pool is narrowed.
    let selected_matches = Memo::new(move |_| {
        let matching: HashSet<String> = filtered.get().into_iter().map(|entry| entry.tld).collect();
        let chosen = selected.get();
        pool.get()
            .into_iter()
            .filter(|entry| chosen.contains(&entry.tld) && matching.contains(&entry.tld))
            .collect::<Vec<_>>()
    });

    let first_gold = Memo::new(move |_| {
        gold_bars(
            &selected_matches.get(),
            first_range.get(),
            TldPrice::registration_cents,
        )
    });
    let renew_gold = Memo::new(move |_| {
        gold_bars(
            &selected_matches.get(),
            renew_range.get(),
            TldPrice::renewal_cents,
        )
    });

    // Results, sorted in the browser. Changing `sort` re-renders this memo
    // and touches no network.
    let rows = Memo::new(move |_| {
        let mut rows = job.get().map(|job| job.results).unwrap_or_default();
        sort_results(&mut rows, sort.get());
        rows
    });

    // Suffixes the current job has not resolved yet, alphabetically.
    let pending = Memo::new(move |_| {
        let Some(job) = job.get() else {
            return Vec::new();
        };
        if !job.is_active() {
            return Vec::new();
        }
        let resolved: HashSet<String> = job.results.iter().map(|row| row.tld.clone()).collect();
        let mut pending: Vec<String> = job
            .tlds
            .iter()
            .filter(|tld| !resolved.contains(*tld))
            .cloned()
            .collect();
        pending.sort();
        pending
    });

    let status_text = Memo::new(move |_| {
        if let Some(message) = error.get() {
            return format!("Error: {message}");
        }
        if loading.get() && job.get().is_none() {
            return "Submitting…".to_owned();
        }
        match job.get() {
            None => "Enter a base name to check the selected suffixes.".to_owned(),
            Some(job) => match job.state.as_str() {
                "queued" => "Queued — Porkbun's rate limit may delay results.".to_owned(),
                "running" if job.running > 0 => format!(
                    "Checking {} of {} · {} on the wire · {} queued",
                    job.completed, job.total, job.running, job.queued
                ),
                "running" => format!(
                    "Checking {} of {} · {} queued",
                    job.completed, job.total, job.queued
                ),
                "done" => format!("Checked {} names.", job.completed),
                "failed" => format!(
                    "Lookup failed: {}",
                    job.error.as_deref().unwrap_or("unknown error")
                ),
                other => format!("State: {other}"),
            },
        }
    });

    let base_caption = Memo::new(move |_| {
        job.get()
            .map(|job| job.base)
            .filter(|base| !base.is_empty())
            .unwrap_or_else(|| base.get())
    });

    let toggle = move |tld: String| {
        let mut chosen = selected.get_untracked();
        if let Some(index) = chosen.iter().position(|current| current == &tld) {
            chosen.remove(index);
        } else {
            chosen.push(tld);
            chosen.sort();
            chosen.dedup();
        }
        set_selected.set(chosen.clone());
        if consent.get_untracked() {
            cookie::write_selection(&chosen);
        }
    };

    let remove = move |tld: &str| {
        let mut chosen = selected.get_untracked();
        chosen.retain(|chosen| chosen != tld);
        set_selected.set(chosen.clone());
        if consent.get_untracked() {
            cookie::write_selection(&chosen);
        }
    };

    let add_all = move |_| {
        let mut chosen = selected.get_untracked();
        for entry in filtered.get_untracked() {
            if !chosen.contains(&entry.tld) {
                chosen.push(entry.tld);
            }
        }
        chosen.sort();
        chosen.dedup();
        set_selected.set(chosen.clone());
        if consent.get_untracked() {
            cookie::write_selection(&chosen);
        }
    };

    let clear_filter = move |_| {
        set_first_pos.set(SLIDER_STEPS);
        set_renew_pos.set(SLIDER_STEPS);
        save_filter();
    };

    let run_lookup = move |requested: String, chosen: Vec<String>| {
        if loading.get() {
            return;
        }
        if requested.is_empty() {
            set_error.set(Some("Enter a base name.".to_owned()));
            return;
        }
        if chosen.is_empty() {
            set_error.set(Some("Choose at least one gTLD before checking.".to_owned()));
            return;
        }

        set_loading.set(true);
        set_error.set(None);
        set_job.set(None);
        set_last_query.set(Some(SearchQuery {
            base: requested.clone(),
            tlds: chosen.clone(),
            first_pos: first_pos.get_untracked(),
            renew_pos: renew_pos.get_untracked(),
        }));

        spawn_local(async move {
            match api::create_lookup(&requested, &chosen).await {
                Ok(mut current) => {
                    let id = current.id.clone();
                    set_job.set(Some(current.clone()));
                    for _ in 0..240 {
                        if current.is_terminal() {
                            break;
                        }
                        TimeoutFuture::new(750).await;
                        match api::get_lookup(&id).await {
                            Ok(next) => {
                                current = next;
                                set_job.set(Some(current.clone()));
                            }
                            Err(message) => {
                                set_error.set(Some(message));
                                break;
                            }
                        }
                    }
                    if !current.is_terminal() && error.get_untracked().is_none() {
                        set_error.set(Some(
                            "The lookup is still queued. Try again in a moment.".to_owned(),
                        ));
                    }
                    set_loading.set(false);
                }
                Err(message) => {
                    set_error.set(Some(message));
                    set_loading.set(false);
                }
            }
        });
    };

    let on_submit = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        let requested = base.get().trim().to_owned();
        let chosen = selected.get_untracked();
        run_lookup(requested, chosen);
    };

    let open_share = move |_| {
        let Some(query) = last_query.get_untracked() else {
            return;
        };
        set_share_open.set(true);
        set_share_loading.set(true);
        set_share_url.set(String::new());
        set_share_error.set(None);
        set_copied.set(false);
        spawn_local(async move {
            match api::create_share(&query.base, &query.tlds, query.first_pos, query.renew_pos)
                .await
            {
                Ok(shared) => {
                    set_share_url.set(share_link(&shared.base, &shared.id));
                    set_share_loading.set(false);
                }
                Err(message) => {
                    set_share_error.set(Some(message));
                    set_share_loading.set(false);
                }
            }
        });
    };

    let copy_share = move |_| {
        let url = share_url.get_untracked();
        if url.is_empty() {
            return;
        }
        set_copied.set(false);
        set_share_error.set(None);
        spawn_local(async move {
            if copy_to_clipboard(&url).await {
                set_copied.set(true);
            } else {
                set_share_error.set(Some(
                    "Could not copy automatically. Select the link and copy it.".to_owned(),
                ));
            }
        });
    };

    // A share link carries the base in the URL and everything else behind the
    // id. Applying it performs the same search, which the result cache makes
    // cheap.
    spawn_local(async move {
        let Some(id) = query_param("stored_query") else {
            return;
        };
        let Some(search) = query_param("search") else {
            return;
        };
        match api::get_share(&id).await {
            Ok(shared) => {
                let base = if shared.base.is_empty() {
                    search
                } else {
                    shared.base.clone()
                };
                set_base.set(base.clone());
                set_selected.set(shared.tlds.clone());
                set_first_pos.set(shared.first_pos.min(SLIDER_STEPS));
                set_renew_pos.set(shared.renew_pos.min(SLIDER_STEPS));
                run_lookup(base, shared.tlds);
            }
            Err(message) => set_error.set(Some(message)),
        }
    });

    view! {
        <main class="page">
            <header class="hero">
                <p class="eyebrow">"Domain availability and prices"</p>
                <h1>"Find a domain"</h1>
            </header>

            <form class="lookup" on:submit=on_submit>
                <label for="base">"Base name"</label>
                <div class="controls">
                    <div class="input-wrap">
                        <input
                            id="base"
                            name="base"
                            type="text"
                            autocomplete="off"
                            autocapitalize="off"
                            spellcheck="false"
                            placeholder="coffee"
                            aria-describedby="base-help"
                            prop:value=move || base.get()
                            on:input=move |event| set_base.set(event_target_value(&event))
                        />
                        <Show when=move || !base.get().is_empty()>
                            <button
                                type="button"
                                class="clear-input"
                                aria-label="Clear search"
                                title="Clear search"
                                on:click=move |_| set_base.set(String::new())
                            >
                                {icon_x()}
                            </button>
                        </Show>
                    </div>
                    <button type="submit" disabled=move || loading.get()>
                        {move || if loading.get() { "Checking…" } else { "Check availability" }}
                    </button>
                    <button
                        type="button"
                        class="filter-toggle"
                        aria-expanded=move || filter_open.get().to_string()
                        aria-controls="gtld-filter"
                        on:click=move |_| set_filter_open.update(|open| *open = !*open)
                    >
                        {icon_filter()}
                        <span>"gTLDs"</span>
                    </button>
                </div>
                <p id="base-help" class="help">
                    "Searching "
                    <strong>{move || format!("{}", selected.get().len())}</strong>
                    " of "
                    <strong>{move || format!("{}", pool.get().len())}</strong>
                    " searchable suffixes."
                </p>

                <div class="selection" role="group" aria-label="Selected suffixes">
                    <For
                        each=move || selected.get()
                        key=|tld| tld.clone()
                        children=move |tld| {
                            let removed = tld.clone();
                            let priced = tld.clone();
                            let prices = Signal::derive(move || {
                                pool.get()
                                    .into_iter()
                                    .find(|entry| entry.tld == priced)
                                    .map(|entry| price_pair(&entry))
                                    .unwrap_or_else(|| "— / —".to_owned())
                            });
                            view! {
                                <button
                                    type="button"
                                    class="pill"
                                    aria-label=format!("Remove .{tld}")
                                    title=format!("Remove .{tld}")
                                    on:click=move |_| remove(&removed)
                                >
                                    <span class="pill-name">{format!(".{tld}")}</span>
                                    <span class="pill-prices" aria-hidden="true">
                                        {move || prices.get()}
                                    </span>
                                    <span class="pill-x" aria-hidden="true">{icon_x()}</span>
                                </button>
                            }
                        }
                    />
                </div>

                <Show when=move || filter_open.get()>
                    <section id="gtld-filter" class="filter" aria-label="gTLDs">
                        <div class="sliders">
                            <div class="slider-block">
                                <label for="first-year">
                                    "1st year ≤ "
                                    <strong>{move || money(first_limit.get())}</strong>
                                </label>
                                <div class="histogram" aria-hidden="true">
                                    {move || bars(first_histogram.get(), first_gold.get())}
                                </div>
                                <input
                                    id="first-year"
                                    type="range"
                                    min="0"
                                    max=SLIDER_STEPS
                                    step="1"
                                    prop:value=move || first_pos.get()
                                    on:input=move |event| {
                                        if let Ok(value) = event_target_value(&event).parse::<u16>() {
                                            set_first_pos.set(snap(value, &first_points.get_untracked()));
                                            save_filter();
                                        }
                                    }
                                />
                            </div>
                            <div class="slider-block">
                                <label for="renewal">
                                    "Renewal ≤ "
                                    <strong>{move || money(renew_limit.get())}</strong>
                                </label>
                                <div class="histogram" aria-hidden="true">
                                    {move || bars(renew_histogram.get(), renew_gold.get())}
                                </div>
                                <input
                                    id="renewal"
                                    type="range"
                                    min="0"
                                    max=SLIDER_STEPS
                                    step="1"
                                    prop:value=move || renew_pos.get()
                                    on:input=move |event| {
                                        if let Ok(value) = event_target_value(&event).parse::<u16>() {
                                            set_renew_pos.set(snap(value, &renew_points.get_untracked()));
                                            save_filter();
                                        }
                                    }
                                />
                            </div>
                        </div>

                        <div class="pool-head">
                            <p>
                                {move || format!("{} suffixes match both filters", filtered.get().len())}
                            </p>
                            <button type="button" class="ghost" on:click=clear_filter>
                                "Clear filter"
                            </button>
                        </div>

                        <div class="pool">
                            <button
                                type="button"
                                class="chip chip-all"
                                on:click=add_all
                                disabled=move || filtered.get().is_empty()
                            >
                                {icon_plus()}
                                <span>"All"</span>
                            </button>
                            <For
                                each=move || filtered.get()
                                key=|entry| entry.tld.clone()
                                children=move |entry| {
                                    let tld = entry.tld.clone();
                                    let added = tld.clone();
                                    let prices = price_pair(&entry);
                                    let is_selected = Signal::derive({
                                        let tld = tld.clone();
                                        move || selected.get().contains(&tld)
                                    });
                                    view! {
                                        <button
                                            type="button"
                                            class="chip"
                                            class:chip-selected=move || is_selected.get()
                                            aria-pressed=move || is_selected.get().to_string()
                                            on:click=move |_| toggle(added.clone())
                                        >
                                            {format!(".{}", entry.tld)}
                                            <span class="chip-prices" aria-hidden="true">
                                                {prices}
                                            </span>
                                        </button>
                                    }
                                }
                            />
                        </div>
                    </section>
                </Show>
            </form>

            <p class="status" role="status" aria-live="polite">
                {move || status_text.get()}
            </p>

            <Show when=move || error.get().is_some()>
                <p class="error" role="alert">{move || error.get().unwrap_or_default()}</p>
            </Show>

            {move || {
                limits.get().map(|view| {
                    let meters: Vec<Meter> = [porkbun_meter(&view), ns_meter(&view)]
                        .into_iter()
                        .flatten()
                        .collect();
                    view! {
                        <section class="capacity" aria-label="Rate-limit queues">
                            <h2>"Rate-limit queues"</h2>
                            {meters
                                .into_iter()
                                .map(|meter| {
                                    let numbers = meter.numbers();
                                    let class = format!("meter-fill level-{}", meter.level);
                                    let style = format!("width:{:.1}%", meter.fill_percent);
                                    view! {
                                        <div class="meter">
                                            <div class="meter-head">
                                                <span class="meter-label">{meter.label}</span>
                                                <span class="meter-numbers">{numbers}</span>
                                            </div>
                                            <div class="meter-track">
                                                <div class=class style=style></div>
                                            </div>
                                        </div>
                                    }
                                })
                                .collect_view()}
                        </section>
                    }
                })
            }}

            <Show when=move || job.get().is_some_and(|job| job.is_active())>
                <p class="rate-note">
                    "Porkbun allows 200 domain checks per minute. A long list can take a "
                    "moment; this page updates itself."
                </p>
            </Show>

            <Show when=move || !rows.get().is_empty() || !pending.get().is_empty()>
                <section class="results" aria-labelledby="results-heading">
                    <div class="results-head">
                        <h2 id="results-heading">"Results"</h2>
                        <div class="results-actions">
                            <button
                                type="button"
                                class="share-button"
                                aria-label="Share search"
                                title="Share search"
                                disabled=move || share_loading.get()
                                on:click=open_share
                            >
                                {icon_share()}
                                <span>"Share"</span>
                            </button>
                            <div class="sort">
                                <label for="sort">"Sort"</label>
                                <select
                                    id="sort"
                                    prop:value=move || sort.get().as_str().to_owned()
                                    on:change=move |event| {
                                        if let Ok(mode) = event_target_value(&event).parse::<SortMode>() {
                                            set_sort.set(mode);
                                        }
                                    }
                                >
                                    {SortMode::ALL
                                        .into_iter()
                                        .map(|mode| view! {
                                            <option value=mode.as_str()>{mode.label()}</option>
                                        })
                                        .collect_view()}
                                </select>
                            </div>
                        </div>
                    </div>

                    <div class="table-wrap">
                        <table>
                            <caption>
                                "Lookup results for "
                                <strong>{move || base_caption.get()}</strong>
                            </caption>
                            <thead>
                                <tr>
                                    <th scope="col">"gTLD"</th>
                                    <th scope="col">"Availability"</th>
                                    <th scope="col">"Registration"</th>
                                    <th scope="col">"Renewal"</th>
                                    <th scope="col">"Details"</th>
                                </tr>
                            </thead>
                            <tbody>
                                <For
                                    each=move || rows.get()
                                    key=|row| row.domain.clone()
                                    children=move |row| {
                                        let status = row.status;
                                        let details = row
                                            .reason
                                            .clone()
                                            .unwrap_or_else(|| source_label(row.price_source));
                                        view! {
                                            <tr class=format!("row row-{}", status.as_str())>
                                                <th scope="row">{format!(".{}", row.tld)}</th>
                                                <td>
                                                    <span class=format!("badge badge-{}", status.as_str())>
                                                        {status_label(status)}
                                                    </span>
                                                </td>
                                                <td class="price">{price(row.registration)}</td>
                                                <td class="price">{price(row.renewal)}</td>
                                                <td class="details">{details}</td>
                                            </tr>
                                        }
                                    }
                                />
                                <For
                                    each=move || pending.get()
                                    key=|tld| format!("pending-{tld}")
                                    children=move |tld| view! {
                                        <tr class="row row-pending">
                                            <th scope="row">{format!(".{tld}")}</th>
                                            <td>
                                                <span class="badge badge-pending">
                                                    <span class="spinner" aria-hidden="true"></span>
                                                    "Checking"
                                                </span>
                                            </td>
                                            <td class="price">"…"</td>
                                            <td class="price">"…"</td>
                                            <td class="details">"Waiting for Porkbun."</td>
                                        </tr>
                                    }
                                />
                            </tbody>
                        </table>
                    </div>
                </section>
            </Show>

            <Show when=move || share_open.get()>
                <div
                    class="modal-backdrop"
                    role="presentation"
                    on:click=move |_| set_share_open.set(false)
                >
                    <section
                        class="share-modal"
                        role="dialog"
                        aria-modal="true"
                        aria-labelledby="share-title"
                        on:click=move |event| event.stop_propagation()
                    >
                        <div class="modal-head">
                            <h2 id="share-title">"Share this search"</h2>
                            <button
                                type="button"
                                class="modal-close"
                                aria-label="Close share dialog"
                                title="Close share dialog"
                                on:click=move |_| set_share_open.set(false)
                            >
                                {icon_x()}
                            </button>
                        </div>

                        <Show when=move || share_loading.get()>
                            <p class="share-note">"Creating a share link…"</p>
                        </Show>

                        <Show when=move || share_error.get().is_some()>
                            <p class="error" role="alert">
                                {move || share_error.get().unwrap_or_default()}
                            </p>
                        </Show>

                        <Show when=move || !share_url.get().is_empty()>
                            <label for="share-link">"Link"</label>
                            <div class="share-link-row">
                                <input
                                    id="share-link"
                                    type="text"
                                    readonly
                                    prop:value=move || share_url.get()
                                />
                                <button type="button" class="copy-button" on:click=copy_share>
                                    {move || if copied.get() { "Copied" } else { "Copy" }}
                                </button>
                            </div>
                            <p class="share-note">
                                "Opening it runs the same search. Names checked in the last "
                                "six hours come from the cache."
                            </p>
                        </Show>
                    </section>
                </div>
            </Show>

            <Show when=move || !consent.get()>
                <aside class="consent" role="region" aria-label="Cookie notice">
                    <p>
                        "By accepting cookies, this page stores your search preferences "
                        "(selected gTLDs, selected price ranges). By not accepting cookies, "
                        "this banner will keep being here, since otherwise how could we know "
                        "you reject them? The spirit of the EU cookie law is to impose "
                        "annoying behavior on Europeans to remind them they're kept safe. "
                        "Enjoy your cookie banner."
                    </p>
                    <button
                        type="button"
                        on:click=move |_| {
                            set_consent.set(true);
                            cookie::write_selection(&selected.get_untracked());
                            cookie::write_filter(
                                first_pos.get_untracked(),
                                renew_pos.get_untracked(),
                            );
                        }
                    >
                        "Allow cookies"
                    </button>
                </aside>
            </Show>
        </main>
    }
}

fn default_selection() -> Vec<String> {
    DEFAULT_TLDS.iter().map(|tld| (*tld).to_owned()).collect()
}

/// The absolute link for a saved search.
fn share_link(base: &str, id: &str) -> String {
    let Some(window) = web_sys::window() else {
        return format!("/?search={base}&stored_query={id}");
    };
    let location = window.location();
    let origin = location.origin().unwrap_or_default();
    let path = location.pathname().unwrap_or_else(|_| "/".to_owned());
    format!("{origin}{path}?search={base}&stored_query={id}")
}

/// One query parameter from the current URL, if it is present.
fn query_param(name: &str) -> Option<String> {
    let search = web_sys::window()?.location().search().ok()?;
    for pair in search.trim_start_matches('?').split('&') {
        if let Some((key, value)) = pair.split_once('=')
            && key == name
        {
            return Some(value.to_owned());
        }
    }
    None
}

/// Copies text through the asynchronous clipboard API.
async fn copy_to_clipboard(text: &str) -> bool {
    let Some(window) = web_sys::window() else {
        return false;
    };
    wasm_bindgen_futures::JsFuture::from(window.navigator().clipboard().write_text(text))
        .await
        .is_ok()
}

/// The minimum and maximum price in a set, in cents.
fn range(cents: &[u64]) -> (u64, u64) {
    let min = cents.iter().copied().min().unwrap_or(1).max(1);
    let max = cents.iter().copied().max().unwrap_or(min).max(min);
    (min, max)
}

/// Maps a slider position logarithmically onto `min..=max` cents.
///
/// A linear map would spend most of its travel above $100 because of a handful
/// of premium suffixes; the log map gives the crowded cheap end real room.
fn price_at(position: u16, min: u64, max: u64) -> u64 {
    if max <= min {
        return max;
    }
    let t = f64::from(position.min(SLIDER_STEPS)) / f64::from(SLIDER_STEPS);
    let min = min as f64;
    let max = max as f64;
    let value = min * (max / min).powf(t);
    (value.round() as u64).clamp(min as u64, max as u64)
}

/// The bar fill, driven by whichever is larger: work already spent or work
/// still waiting. The text shows both numbers separately.
fn fill_percent(waiting: u64, used: u32, limit: u32) -> f64 {
    if limit == 0 {
        return 0.0;
    }
    let pressure = u64::from(used).max(waiting);
    (pressure as f64 / f64::from(limit) * 100.0).min(100.0)
}

fn fraction(used: u32, limit: u32) -> f64 {
    if limit == 0 {
        0.0
    } else {
        f64::from(used) / f64::from(limit)
    }
}

fn level(fraction: f64) -> &'static str {
    if fraction <= 0.0 {
        "gray"
    } else if fraction < 0.5 {
        "green"
    } else if fraction < 0.8 {
        "orange"
    } else {
        "red"
    }
}

fn porkbun_meter(view: &LimitsView) -> Option<Meter> {
    let bulk = view.limits.iter().find(|usage| usage.bucket == "bulk")?;
    let pressure = view
        .limits
        .iter()
        .filter(|usage| usage.bucket != "ns")
        .map(|usage| fraction(usage.used, usage.limit))
        .fold(0.0, f64::max);
    Some(Meter {
        label: "Porkbun check",
        waiting: view.queued,
        in_flight: view.in_flight,
        used: bulk.used,
        limit: bulk.limit,
        unit: bulk.unit.clone(),
        window_seconds: bulk.window_seconds,
        reset_seconds: bulk.reset_seconds,
        fill_percent: fill_percent(view.queued, bulk.used, bulk.limit),
        level: level(pressure),
    })
}

fn ns_meter(view: &LimitsView) -> Option<Meter> {
    let ns = view.limits.iter().find(|usage| usage.bucket == "ns")?;
    Some(Meter {
        label: "NS resolution",
        waiting: view.ns.queued,
        in_flight: view.ns.in_flight,
        used: ns.used,
        limit: ns.limit,
        unit: ns.unit.clone(),
        window_seconds: ns.window_seconds,
        reset_seconds: ns.reset_seconds,
        fill_percent: fill_percent(view.ns.queued, ns.used, ns.limit),
        level: level(fraction(ns.used, ns.limit)),
    })
}

/// The inverse of [`price_at`]: where a price sits on the slider.
fn slider_position(cents: u64, min: u64, max: u64) -> u16 {
    if max <= min {
        return SLIDER_STEPS;
    }
    let t = ((cents.max(min) as f64) / min as f64).ln() / ((max as f64) / min as f64).ln();
    (t * f64::from(SLIDER_STEPS))
        .round()
        .clamp(0.0, f64::from(SLIDER_STEPS)) as u16
}

/// Every price in the pool becomes one snap point, and equal prices share one.
fn sticky_points(prices: impl Iterator<Item = u64>, (min, max): (u64, u64)) -> Vec<u16> {
    let mut points: Vec<u16> = prices
        .map(|cents| slider_position(cents, min, max))
        .collect();
    points.push(0);
    points.push(SLIDER_STEPS);
    points.sort_unstable();
    points.dedup();
    points
}

/// The nearest point the slider is allowed to rest on.
fn snap(position: u16, points: &[u16]) -> u16 {
    points
        .iter()
        .copied()
        .min_by_key(|point| point.abs_diff(position))
        .unwrap_or(position)
}

/// Whether a price is inside the limit. A missing price only passes at the
/// top of the slider, where the user has asked for everything.
fn within(price: Option<u64>, limit: u64, at_max: bool) -> bool {
    match price {
        Some(cents) => cents <= limit,
        None => at_max,
    }
}

/// Cumulative counts at each bar, as fractions of the largest logarithm.
fn histogram(entries: &[Option<u64>], (min, max): (u64, u64)) -> Vec<f64> {
    let total = entries.iter().flatten().count().max(1);
    let scale = (1.0 + total as f64).ln();
    (1..=HISTOGRAM_BARS)
        .map(|bar| {
            let position = (bar * usize::from(SLIDER_STEPS) / HISTOGRAM_BARS) as u16;
            let limit = price_at(position, min, max);
            let caught = entries
                .iter()
                .flatten()
                .filter(|cents| **cents <= limit)
                .count();
            (1.0 + caught as f64).ln() / scale
        })
        .collect()
}

/// Which histogram bar a price falls in.
fn bar_for(cents: u64, range: (u64, u64)) -> usize {
    let position = usize::from(slider_position(cents, range.0, range.1));
    (position * HISTOGRAM_BARS / usize::from(SLIDER_STEPS)).min(HISTOGRAM_BARS - 1)
}

/// Marks the bars that hold one of the selected suffixes.
fn gold_bars(
    entries: &[TldPrice],
    range: (u64, u64),
    price: fn(&TldPrice) -> Option<u64>,
) -> Vec<bool> {
    let mut bars = vec![false; HISTOGRAM_BARS];
    for cents in entries.iter().filter_map(price) {
        bars[bar_for(cents, range)] = true;
    }
    bars
}

fn bars(heights: Vec<f64>, gold: Vec<bool>) -> impl IntoView {
    heights
        .into_iter()
        .enumerate()
        .map(|(index, height)| {
            let height = (height * 100.0).clamp(2.0, 100.0);
            let class = if gold.get(index).copied().unwrap_or(false) {
                "histogram-bar histogram-bar-gold"
            } else {
                "histogram-bar"
            };
            view! { <span class=class style=format!("height:{height:.1}%")></span> }
        })
        .collect_view()
}

fn money(cents: u64) -> String {
    format!("${:.2}", cents as f64 / 100.0)
}

/// The gold line under a pill or chip: first year / renewal, with a single
/// number when both are the same.
fn price_pair(entry: &TldPrice) -> String {
    let registration = entry.registration_cents();
    let renewal = entry.renewal_cents();
    match (registration, renewal) {
        (Some(first), Some(renew)) if first == renew => money(first),
        _ => {
            let price = |cents: Option<u64>| cents.map(money).unwrap_or_else(|| "—".to_owned());
            format!("{} / {}", price(registration), price(renewal))
        }
    }
}

fn price(price: Option<Price>) -> String {
    price
        .map(|price| price.to_string())
        .unwrap_or_else(|| "—".to_owned())
}

fn status_label(status: DomainStatus) -> &'static str {
    match status {
        DomainStatus::Available => "Available",
        DomainStatus::Taken => "Taken",
        DomainStatus::Unknown => "Unknown",
        DomainStatus::Invalid => "Invalid",
    }
}

fn source_label(source: PriceSource) -> String {
    match source {
        PriceSource::PorkbunCheck => "Porkbun check",
        PriceSource::PricingTable => "Public price table",
        PriceSource::NsDelegation => "Delegated — no check spent",
        PriceSource::None => "",
    }
    .to_owned()
}

/// Font Awesome Free's `xmark`, 384×512.
fn icon_x() -> impl IntoView {
    view! {
        <svg class="icon" viewBox="0 0 384 512" aria-hidden="true" focusable="false">
            <path d="M342.6 150.6c12.5-12.5 12.5-32.8 0-45.3s-32.8-12.5-45.3 0L192 210.7 86.6 105.4c-12.5-12.5-32.8-12.5-45.3 0s-12.5 32.8 0 45.3L146.7 256 41.4 361.4c-12.5 12.5-12.5 32.8 0 45.3s32.8 12.5 45.3 0L192 301.3 297.4 406.6c12.5 12.5 32.8 12.5 45.3 0s12.5-32.8 0-45.3L237.3 256 342.6 150.6z"></path>
        </svg>
    }
}

/// Font Awesome Free's `plus`, 448×512.
fn icon_plus() -> impl IntoView {
    view! {
        <svg class="icon" viewBox="0 0 448 512" aria-hidden="true" focusable="false">
            <path d="M256 80c0-17.7-14.3-32-32-32s-32 14.3-32 32V224H48c-17.7 0-32 14.3-32 32s14.3 32 32 32H192V432c0 17.7 14.3 32 32 32s32-14.3 32-32V288H400c17.7 0 32-14.3 32-32s-14.3-32-32-32H256V80z"></path>
        </svg>
    }
}

/// Font Awesome Free's `share-nodes`, 448×512.
fn icon_share() -> impl IntoView {
    view! {
        <svg class="icon" viewBox="0 0 448 512" aria-hidden="true" focusable="false">
            <path d="M352 224c53 0 96-43 96-96s-43-96-96-96-96 43-96 96c0 4 .2 8 .7 11.9l-94.1 47C145.4 170.2 125.9 160 104 160c-53 0-96 43-96 96s43 96 96 96c21.9 0 41.4-10.2 54.6-26l94.1 47c-.5 3.9-.7 7.8-.7 11.9 0 53 43 96 96 96s96-43 96-96-43-96-96-96c-21.9 0-41.4 10.2-54.6 26l-94.1-47c.5-3.9.7-7.8.7-11.9s-.2-8-.7-11.9l94.1-47c13.2 15.8 32.7 26 54.6 26z"></path>
        </svg>
    }
}

/// Font Awesome Free's `sliders`, 512×512.
fn icon_filter() -> impl IntoView {
    view! {
        <svg class="icon" viewBox="0 0 512 512" aria-hidden="true" focusable="false">
            <path d="M0 416c0 17.7 14.3 32 32 32l54.7 0c12.3 28.3 40.5 48 73.3 48s61-19.7 73.3-48L480 448c17.7 0 32-14.3 32-32s-14.3-32-32-32l-246.7 0c-12.3-28.3-40.5-48-73.3-48s-61 19.7-73.3 48L32 384c-17.7 0-32 14.3-32 32zm128 0a32 32 0 1 1 64 0 32 32 0 1 1 -64 0zM320 256a32 32 0 1 1 64 0 32 32 0 1 1 -64 0zm32-80c-32.8 0-61 19.7-73.3 48L32 224c-17.7 0-32 14.3-32 32s14.3 32 32 32l246.7 0c12.3 28.3 40.5 48 73.3 48s61-19.7 73.3-48l54.7 0c17.7 0 32-14.3 32-32s-14.3-32-32-32l-54.7 0c-12.3-28.3-40.5-48-73.3-48zM192 128a32 32 0 1 1 0-64 32 32 0 1 1 0 64zm73.3-64C253 35.7 224.8 16 192 16s-61 19.7-73.3 48L32 64C14.3 64 0 78.3 0 96s14.3 32 32 32l86.7 0c12.3 28.3 40.5 48 73.3 48s61-19.7 73.3-48L480 128c17.7 0 32-14.3 32-32s-14.3-32-32-32L265.3 64z"></path>
        </svg>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_slider_is_logarithmic_and_clamped() {
        assert_eq!(price_at(0, 100, 2_575_18), 100);
        assert_eq!(price_at(SLIDER_STEPS, 100, 2_575_18), 2_575_18);
        let midpoint = price_at(SLIDER_STEPS / 2, 100, 2_575_18);
        assert!(midpoint > 1_000 && midpoint < 100_000, "{midpoint}");
        assert_eq!(price_at(SLIDER_STEPS / 2, 500, 500), 500);
    }

    #[test]
    fn a_missing_price_only_passes_at_the_top() {
        assert!(within(Some(500), 1_000, false));
        assert!(!within(Some(1_500), 1_000, false));
        assert!(!within(None, 1_000, false));
        assert!(within(None, 1_000, true));
    }

    #[test]
    fn the_slider_only_sticks_to_prices_in_the_pool() {
        let points = sticky_points([100, 500, 500, 1_000].into_iter(), (100, 1_000));
        assert_eq!(points, [0, 699, 1_000]);
        assert_eq!(snap(690, &points), 699);
        assert_eq!(snap(10, &points), 0);
        assert_eq!(snap(990, &points), 1_000);
    }

    #[test]
    fn gold_bars_follow_the_selected_rows() {
        let entries = vec![TldPrice {
            tld: "com".to_owned(),
            registration: Some("$11.81".to_owned()),
            renewal: Some("$11.81".to_owned()),
        }];
        let bars = gold_bars(&entries, (100, 1_000), TldPrice::registration_cents);
        assert_eq!(bars.iter().filter(|gold| **gold).count(), 1);
    }

    #[test]
    fn the_histogram_is_cumulative() {
        let entries = [Some(100), Some(200), Some(1_000)];
        let heights = histogram(&entries, (100, 1_000));
        assert_eq!(heights.len(), HISTOGRAM_BARS);
        assert!(heights.windows(2).all(|pair| pair[0] <= pair[1]));
    }
}
