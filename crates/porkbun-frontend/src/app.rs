//! The single page: a base-name form, a live status line, and a results
//! table whose sorting never calls the server again.

use gloo_timers::future::TimeoutFuture;
use leptos::prelude::*;
use leptos::task::spawn_local;
use porkbun_core::{DomainStatus, Price, PriceSource, SortMode, sort_results};

use crate::api;
use crate::model::JobView;

#[component]
pub fn App() -> impl IntoView {
    let (base, set_base) = signal(String::new());
    let (job, set_job) = signal(None::<JobView>);
    let (error, set_error) = signal(None::<String>);
    let (loading, set_loading) = signal(false);
    let (sort, set_sort) = signal(SortMode::Default);
    let (tld_count, set_tld_count) = signal(0_usize);

    spawn_local(async move {
        if let Ok(tlds) = api::gtlds().await {
            set_tld_count.set(tlds.len());
        }
    });

    // One dataset, sorted in the browser. Changing `sort` re-renders this
    // memo and touches no network.
    let rows = Memo::new(move |_| {
        let mut rows = job.get().map(|job| job.results).unwrap_or_default();
        sort_results(&mut rows, sort.get());
        rows
    });

    let status_text = Memo::new(move |_| {
        if let Some(message) = error.get() {
            return format!("Error: {message}");
        }
        if loading.get() && job.get().is_none() {
            return "Submitting…".to_owned();
        }
        match job.get() {
            None => "Enter a base name to check every approved TLD.".to_owned(),
            Some(job) => match job.state.as_str() {
                "queued" => "Queued — Porkbun's rate limit may delay results.".to_owned(),
                "running" => format!("Checking {} of {}…", job.completed, job.total),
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

    let on_submit = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        if loading.get() {
            return;
        }
        let requested = base.get().trim().to_owned();
        if requested.is_empty() {
            set_error.set(Some("Enter a base name.".to_owned()));
            return;
        }

        set_loading.set(true);
        set_error.set(None);
        set_job.set(None);

        spawn_local(async move {
            match api::create_lookup(&requested).await {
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

    view! {
        <main class="page">
            <header class="hero">
                <p class="eyebrow">"Porkbun availability and prices"</p>
                <h1>"Find a domain"</h1>
                <p class="intro">
                    "One name, every approved TLD. Delegated names are removed before "
                    "they spend a Porkbun check; Porkbun still has the final say."
                </p>
            </header>

            <form class="lookup" on:submit=on_submit>
                <label for="base">"Base name"</label>
                <div class="controls">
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
                    <button type="submit" disabled=move || loading.get()>
                        {move || if loading.get() { "Checking…" } else { "Check availability" }}
                    </button>
                </div>
                <p id="base-help" class="help">
                    "Enter one label, such as “coffee”. Checking "
                    {move || if tld_count.get() == 0 { "every approved TLD".to_owned() } else { format!("{} approved TLDs", tld_count.get()) }}
                    "."
                </p>
            </form>

            <p class="status" role="status" aria-live="polite">
                {move || status_text.get()}
            </p>

            <Show when=move || error.get().is_some()>
                <p class="error" role="alert">{move || error.get().unwrap_or_default()}</p>
            </Show>

            <Show when=move || job.get().is_some_and(|job| job.is_active())>
                <p class="rate-note">
                    "Porkbun allows 200 domain checks per minute. A long list can take a "
                    "moment; this page updates itself."
                </p>
            </Show>

            <Show when=move || !rows.get().is_empty()>
                <section class="results" aria-labelledby="results-heading">
                    <div class="results-head">
                        <h2 id="results-heading">"Results"</h2>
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
                            </tbody>
                        </table>
                    </div>
                </section>
            </Show>

            <footer class="footer">
                <p>
                    "Availability and prices are Porkbun's, fetched through a shared, "
                    "rate-limited queue. A delegated name is reported taken without a check."
                </p>
            </footer>
        </main>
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
