// A deterministic stand-in for domaind, for the browser suite.
//
// It speaks the daemon's small JSON API and advances a job through queued ->
// running -> done on successive reads. No Porkbun call, no credentials, no
// database: the suite is about the page, not the pipeline.

import http from "node:http";
import { randomUUID } from "node:crypto";

const PORT = 18080;
const jobs = new Map();
const shares = new Map();
let nextId = 1;

const results = [
  {
    domain: "coffee.com",
    tld: "com",
    status: "available",
    registration: "9.73",
    renewal: "10.73",
    price_source: "porkbun_check",
    checked_at: 1,
    reason: null,
  },
  {
    domain: "coffee.app",
    tld: "app",
    status: "available",
    registration: "10.00",
    renewal: "11.00",
    price_source: "porkbun_check",
    checked_at: 1,
    reason: null,
  },
  {
    domain: "coffee.dev",
    tld: "dev",
    status: "available",
    registration: "12.00",
    renewal: "12.00",
    price_source: "porkbun_check",
    checked_at: 1,
    reason: null,
  },
  {
    domain: "coffee.io",
    tld: "io",
    status: "unknown",
    registration: null,
    renewal: null,
    price_source: "none",
    checked_at: 1,
    reason: "the registry did not answer; retry",
  },
  {
    domain: "coffee.bad",
    tld: "bad",
    status: "invalid",
    registration: null,
    renewal: null,
    price_source: "none",
    checked_at: 1,
    reason: "Unsupported TLD",
  },
  {
    domain: "coffee.taken",
    tld: "taken",
    status: "taken",
    registration: "5.00",
    renewal: "6.00",
    price_source: "ns_delegation",
    checked_at: 1,
    reason: "has NS records, so already delegated",
  },
];

function send(response, status, body, type = "application/json") {
  const payload = type === "application/json" ? JSON.stringify(body) : body;
  response.writeHead(status, {
    "content-type": type,
    "cache-control": "no-store",
    "content-length": Buffer.byteLength(payload),
  });
  response.end(payload);
}

function readBody(request) {
  return new Promise((resolve, reject) => {
    const chunks = [];
    request.on("data", (chunk) => chunks.push(chunk));
    request.on("end", () => {
      try {
        resolve(
          chunks.length ? JSON.parse(Buffer.concat(chunks).toString()) : {},
        );
      } catch (error) {
        reject(error);
      }
    });
    request.on("error", reject);
  });
}

const server = http.createServer(async (request, response) => {
  const url = new URL(request.url, `http://127.0.0.1:${PORT}`);

  if (request.method === "GET" && url.pathname === "/healthz") {
    return send(response, 200, "ok", "text/plain");
  }
  if (request.method === "GET" && url.pathname === "/metrics") {
    return send(
      response,
      200,
      "# TYPE domain_service_queue_queued gauge\ndomain_service_queue_queued 0\n",
      "text/plain",
    );
  }
  if (request.method === "POST" && url.pathname === "/v1/jobs") {
    const body = await readBody(request);
    if (typeof body.base !== "string" || body.base.includes(".")) {
      return send(response, 400, {
        error: "enter one label, not a full domain",
      });
    }
    const id = `job-${nextId++}`;
    const job = {
      id,
      base: body.base,
      state: "queued",
      total: results.length,
      completed: 0,
      queued: results.length,
      running: 0,
      tlds: Array.isArray(body.tlds) ? body.tlds : [],
      results: [],
      error: null,
    };
    jobs.set(id, { job, reads: 0 });
    return send(response, 201, job);
  }
  if (request.method === "POST" && url.pathname === "/v1/shares") {
    const body = await readBody(request);
    if (typeof body.base !== "string" || body.base.includes(".")) {
      return send(response, 400, {
        error: "enter one label, not a full domain",
      });
    }
    if (!Array.isArray(body.tlds) || body.tlds.length === 0) {
      return send(response, 400, { error: "no TLDs were selected" });
    }
    const shared = {
      id: randomUUID(),
      base: body.base,
      tlds: body.tlds,
      first_pos: Number(body.first_pos) || 0,
      renew_pos: Number(body.renew_pos) || 0,
      created_at: 1,
    };
    shares.set(shared.id, shared);
    return send(response, 201, shared);
  }
  const shareMatch = url.pathname.match(/^\/v1\/shares\/([^/]+)$/);
  if (request.method === "GET" && shareMatch) {
    const shared = shares.get(shareMatch[1]);
    if (!shared) {
      return send(response, 404, { error: "no shared query" });
    }
    return send(response, 200, shared);
  }
  const match = url.pathname.match(/^\/v1\/jobs\/([^/]+)$/);
  if (request.method === "GET" && match) {
    const entry = jobs.get(match[1]);
    if (!entry) {
      return send(response, 404, { error: "no job" });
    }
    entry.reads += 1;
    if (entry.reads === 1) {
      entry.job.state = "queued";
      entry.job.completed = 0;
      entry.job.queued = results.length;
      entry.job.running = 0;
      entry.job.results = [];
    } else if (entry.reads === 2) {
      entry.job.state = "running";
      entry.job.completed = 3;
      entry.job.running = 3;
      entry.job.queued = results.length - 3;
      entry.job.results = results.slice(0, 3);
    } else {
      entry.job.state = "done";
      entry.job.completed = results.length;
      entry.job.running = 0;
      entry.job.queued = 0;
      entry.job.results = results;
    }
    return send(response, 200, entry.job);
  }
  if (request.method === "GET" && url.pathname === "/v1/gtlds") {
    return send(response, 200, { tlds: results.map((result) => result.tld) });
  }
  if (request.method === "GET" && url.pathname === "/v1/queue") {
    return send(response, 200, {
      queued: 0,
      in_flight: 0,
      throttled: 0,
      completed: 0,
      failed: 0,
      batches: 0,
      last_limit: null,
      limits: [
        {
          bucket: "bulk",
          used: 0,
          limit: 200,
          unit: "domains",
          window_seconds: 60,
          reset_seconds: 0,
        },
        {
          bucket: "single",
          used: 0,
          limit: 10,
          unit: "requests",
          window_seconds: 10,
          reset_seconds: 0,
        },
        {
          bucket: "ns",
          used: 0,
          limit: 30,
          unit: "requests",
          window_seconds: 1,
          reset_seconds: 0,
        },
      ],
      ns: { queued: 0, in_flight: 0, completed: 0, failed: 0 },
    });
  }
  send(response, 404, { error: "not found" });
});

server.listen(PORT, "127.0.0.1", () => {
  console.error(`fixture daemon listening on http://127.0.0.1:${PORT}`);
});
