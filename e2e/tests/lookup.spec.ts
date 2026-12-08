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

test("a lookup moves through queued, running and done, and sorts locally", async ({
  page,
}) => {
  const requests = lookupRequests(page);
  await page.goto("/");

  await expect(
    page.getByRole("heading", { level: 1, name: "Find a domain" }),
  ).toBeVisible();
  await expect(page.getByLabel("Base name")).toBeVisible();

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

  // Default order: available first, cheapest registration, then TLD.
  await expect(rows.nth(1)).toContainText(".com");
  await expect(rows.nth(1)).toContainText("Available");
  await expect(rows.nth(1)).toContainText("$9.73");

  // Sorting is client-side: no extra lookup request may leave the page.
  const before = requests.length;
  await page.getByLabel("Sort").selectOption("registration_desc");
  await expect(rows.nth(1)).toContainText(".dev");
  await expect(rows.nth(1)).toContainText("$12.00");
  await page.waitForTimeout(500);
  expect(requests.length).toBe(before);

  // The availability-only mode ignores price and keeps available first,
  // then sorts by TLD; .app is the first available name alphabetically.
  await page.getByLabel("Sort").selectOption("availability_only");
  await expect(rows.nth(1)).toContainText(".app");
  await expect(rows.nth(1)).toContainText("Available");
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
  await page.getByLabel("Base name").fill("coffee");
  await page.getByRole("button", { name: "Check availability" }).click();
  await expect(page.getByRole("status")).toContainText("Checked 6 names", {
    timeout: 10_000,
  });

  const table = page.getByRole("table");
  await expect(table.getByRole("columnheader")).toHaveCount(5);
  await expect(table.getByRole("rowheader")).toHaveCount(6);
  await expect(table).toContainText("Lookup results for");
});

test("the form and table stay usable at a phone width", async ({ page }) => {
  await page.setViewportSize({ width: 375, height: 812 });
  await page.goto("/");
  await page.getByLabel("Base name").fill("coffee");
  await page.getByRole("button", { name: "Check availability" }).click();
  await expect(page.getByRole("status")).toContainText("Checked 6 names", {
    timeout: 10_000,
  });
  await expect(page.getByRole("table")).toBeVisible();
  await expect(page.getByLabel("Sort")).toBeVisible();
});
