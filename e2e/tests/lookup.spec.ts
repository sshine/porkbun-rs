import { test, expect } from "@playwright/test";

function lookupRequests(page: import("@playwright/test").Page): string[] {
  const requests: string[] = [];
  page.on("request", (request) => {
    const url = new URL(request.url());
    if (url.pathname.startsWith("/api/lookup")) {
      requests.push(`${request.method()} ${url.pathname}`);
    }
  });
  return requests;
}

async function check(page: import("@playwright/test").Page, base = "coffee") {
  await page.getByLabel("Base name").fill(base);
  await page.getByRole("button", { name: "Check availability" }).click();
  await expect(page.getByRole("status")).toContainText(/Checked \d+ names/, {
    timeout: 10_000,
  });
}

test("a first visit selects com, net and org and offers the cookie notice", async ({
  page,
}) => {
  await page.goto("/");

  await expect(
    page.getByRole("heading", { level: 1, name: "Find a domain" }),
  ).toBeVisible();
  await expect(page.getByLabel("Base name")).toBeVisible();

  const selection = page.getByRole("group", { name: "Selected suffixes" });
  await expect(selection).toContainText(".com");
  await expect(selection).toContainText(".net");
  await expect(selection).toContainText(".org");
  await expect(selection.locator(".pill-prices").first()).toContainText(
    /^\$\d+\.\d{2}( \/ \$\d+\.\d{2})?$/,
  );
  await expect(
    page.getByRole("region", { name: "Cookie notice" }),
  ).toBeVisible();
});

test("the rate-limit meter shows both queues", async ({ page }) => {
  await page.goto("/");
  const capacity = page.getByRole("region", { name: "Rate-limit queues" });
  await expect(capacity).toBeVisible();
  await expect(capacity).toContainText("Porkbun check");
  await expect(capacity).toContainText("NS resolution");
  await expect(capacity).toContainText("200");
});

test("a lookup moves through queued, running and done, and sorts locally", async ({
  page,
}) => {
  const requests = lookupRequests(page);
  await page.goto("/");

  await page.getByLabel("Base name").fill("coffee");
  await page.getByRole("button", { name: "Check availability" }).click();

  const status = page.getByRole("status");
  await expect(status).toContainText("Queued");
  await expect(status).toContainText("Checking 3 of 6", { timeout: 8_000 });
  await expect(status).toContainText("Checked 6 names", { timeout: 8_000 });

  const table = page.getByRole("table");
  await expect(table).toBeVisible();
  const rows = table.getByRole("row");
  await expect(rows).toHaveCount(7); // the header and six results

  // Default order: the $5–10 bucket first, alphabetically inside it.
  await expect(rows.nth(1)).toContainText(".app");
  await expect(rows.nth(1)).toContainText("Available");
  await expect(rows.nth(1)).toContainText("$10.00");

  // Sorting is client-side: no extra lookup request may leave the page.
  const before = requests.length;
  await page.getByLabel("Sort").selectOption("gtld_asc");
  await expect(rows.nth(1)).toContainText(".app");
  await expect(rows.nth(2)).toContainText(".bad");
  await expect(rows.nth(3)).toContainText(".com");
  await page.waitForTimeout(500);
  expect(requests.length).toBe(before);
});

test("unresolved suffixes show a spinner while the job runs", async ({
  page,
}) => {
  await page.goto("/");
  await page.getByLabel("Base name").fill("coffee");
  await page.getByRole("button", { name: "Check availability" }).click();

  await expect(page.getByRole("status")).toContainText("Checking 3 of 6", {
    timeout: 8_000,
  });
  await expect(page.getByText("Checking").first()).toBeVisible();
  await expect(page.getByRole("status")).toContainText("Checked 6 names", {
    timeout: 8_000,
  });
});

test("the filter narrows the pool and All adds what it shows", async ({
  page,
}) => {
  await page.goto("/");
  await page.getByRole("button", { name: "gTLDs", exact: true }).click();

  const filter = page.getByRole("region", { name: "gTLDs" });
  await expect(filter).toBeVisible();
  await expect(filter.getByLabel(/1st year/)).toBeVisible();
  await expect(filter.getByLabel(/Renewal/)).toBeVisible();
  await expect(
    filter.getByRole("button", { name: "Clear filter" }),
  ).toBeVisible();

  const chips = filter.locator(".chip:not(.chip-all)");
  const before = await chips.count();
  expect(before).toBeGreaterThan(100);

  // The $1 slider position is the cheapest price in the pool, so only a
  // handful of suffixes remain; dragging it to the far left is enough.
  await filter.getByLabel(/1st year/).evaluate((el) => {
    const input = el as HTMLInputElement;
    input.value = "0";
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await expect
    .poll(async () => await chips.count(), { timeout: 5_000 })
    .toBeLessThan(before);

  await filter.getByRole("button", { name: "Clear filter" }).click();
  await expect.poll(async () => await chips.count()).toBe(before);

  await filter.getByRole("button", { name: "All", exact: true }).click();
  const selection = page.getByRole("group", { name: "Selected suffixes" });
  await expect(selection.locator(".pill")).toHaveCount(before);
});

test("a selected chip toggles off with a second click", async ({ page }) => {
  await page.goto("/");
  await page.getByRole("button", { name: "gTLDs", exact: true }).click();

  const filter = page.getByRole("region", { name: "gTLDs" });
  const chip = filter.getByRole("button", { name: ".app", exact: true });
  const selection = page.getByRole("group", { name: "Selected suffixes" });

  await chip.click();
  await expect(selection).toContainText(".app");

  await chip.click();
  await expect(selection).not.toContainText(".app");
});

test("slider positions survive a consented reload", async ({ page }) => {
  await page.goto("/");
  await page.getByRole("button", { name: "gTLDs", exact: true }).click();
  await page.getByRole("button", { name: "Allow cookies" }).click();

  const first = page.getByLabel(/1st year/);
  await first.evaluate((el) => {
    const input = el as HTMLInputElement;
    input.value = "503";
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await expect(first).not.toHaveValue("1000");
  const stored = await first.inputValue();

  await page.reload();
  await page.getByRole("button", { name: "gTLDs", exact: true }).click();
  await expect(page.getByLabel(/1st year/)).toHaveValue(stored);
  await expect(page.locator(".histogram-bar-gold").first()).toBeAttached();
});

test("a search can be shared and the link reproduces it", async ({ page }) => {
  await page.goto("/");
  await page.getByRole("button", { name: "gTLDs", exact: true }).click();
  const first = page.getByLabel(/1st year/);
  await first.evaluate((el) => {
    const input = el as HTMLInputElement;
    input.value = "503";
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
  const firstPosition = await first.inputValue();
  await page.getByRole("button", { name: "gTLDs", exact: true }).click();

  await check(page);
  await page.getByRole("button", { name: "Share search" }).click();

  const dialog = page.getByRole("dialog", { name: "Share this search" });
  await expect(dialog).toBeVisible();
  const linkInput = dialog.getByLabel("Link");
  await expect(linkInput).toHaveValue(
    /\?search=coffee&stored_query=[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/,
  );

  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();

  await page.getByRole("button", { name: "Share search" }).click();
  const reopened = page.getByRole("dialog", { name: "Share this search" });
  await expect(reopened.getByLabel("Link")).toHaveValue(
    /\?search=coffee&stored_query=[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/,
  );
  const link = await reopened.getByLabel("Link").inputValue();

  await page.context().grantPermissions(["clipboard-write"]);
  await reopened.getByRole("button", { name: "Copy" }).click();
  await expect(reopened.getByRole("button", { name: "Copied" })).toBeVisible();

  await page.goto(link);
  await expect(page.getByLabel("Base name")).toHaveValue("coffee");
  await expect(
    page.getByRole("group", { name: "Selected suffixes" }),
  ).toContainText(".com");
  await expect(page.getByRole("status")).toContainText(
    /Submitting|Queued|Checking|Checked/,
  );

  await page.getByRole("button", { name: "gTLDs", exact: true }).click();
  await expect(page.getByLabel(/1st year/)).toHaveValue(firstPosition);
});

test("a pill can be removed and the selection survives a consented reload", async ({
  page,
}) => {
  await page.goto("/");
  const selection = page.getByRole("group", { name: "Selected suffixes" });
  await selection.getByRole("button", { name: "Remove .net" }).click();
  await expect(selection).not.toContainText(".net");

  await page
    .getByRole("region", { name: "Cookie notice" })
    .getByRole("button")
    .click();
  await expect(
    page.getByRole("region", { name: "Cookie notice" }),
  ).toBeHidden();

  await page.reload();
  const reloaded = page.getByRole("group", { name: "Selected suffixes" });
  await expect(reloaded).toContainText(".com");
  await expect(reloaded).toContainText(".org");
  await expect(reloaded).not.toContainText(".net");
});

test("the search field can be cleared with its × button", async ({ page }) => {
  await page.goto("/");
  const input = page.getByLabel("Base name");
  await input.fill("coffee");
  await page.getByRole("button", { name: "Clear search" }).click();
  await expect(input).toHaveValue("");
});

test("the form submits from the keyboard", async ({ page }) => {
  await page.goto("/");
  const input = page.getByLabel("Base name");
  await input.focus();
  await input.fill("tea");
  await input.press("Enter");
  await expect(page.getByRole("status")).toContainText(
    /Queued|Checking|Checked/,
  );
});

test("a full domain is rejected with a visible message", async ({ page }) => {
  await page.goto("/");
  await page.getByLabel("Base name").fill("coffee.com");
  await page.getByRole("button", { name: "Check availability" }).click();
  await expect(page.getByRole("alert")).toContainText("one label");
});

test("the table exposes real headers and a caption", async ({ page }) => {
  await page.goto("/");
  await check(page);

  const table = page.getByRole("table");
  await expect(table.getByRole("columnheader")).toHaveCount(5);
  await expect(table.getByRole("rowheader")).toHaveCount(6);
  await expect(table).toContainText("Lookup results for");
});

test("the form, pills and table stay usable at a phone width", async ({
  page,
}) => {
  await page.setViewportSize({ width: 375, height: 812 });
  await page.goto("/");
  await check(page);
  await expect(page.getByRole("table")).toBeVisible();
  await expect(page.getByLabel("Sort")).toBeVisible();
  await expect(
    page.getByRole("group", { name: "Selected suffixes" }),
  ).toBeVisible();
});
