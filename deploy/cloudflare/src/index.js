import { DurableObject } from "cloudflare:workers";

const PORT = 8080;
const HEALTH_PATH = "/healthz";
// Keep the container warm between agent turns; it scales to zero after this.
const INACTIVITY_TIMEOUT_MS = 10 * 60 * 1000;
const READY_ATTEMPTS = 120;
const READY_INTERVAL_MS = 250;
// Chromium (captcha worker) needs more than the 1 GiB `basic` size.
const INSTANCE_TYPE = "standard-1";

// Values copied from Worker secrets into the container at start. Only names
// live in the repository; `wrangler secret put` or the Deploy Cloudflare
// workflow supplies the values.
const CONTAINER_ENV_KEYS = [
	"GNVIPI_MASTER_KEY",
	"GNVIPI_MASTER_KEY_VERSION",
	"GNVIPI_ROOT_PASSWORD",
	"GNVIPI_ROOT_EMAIL",
	"GNVIPI_DATABASE_URL",
	"GNVIPI_PUBLIC_URL",
	"GNVIPI_DB_MAX_CONNS",
	"GNVIPI_TRUSTED_PROXIES",
	"GNVIPI_GATEWAY_KEY",
	"GNVIPI_ADMIN_TOKEN",
	"GNVIPI_PASSWORD_PEPPER",
	"GNVIPI_PASSWORD_ARGON2_MEMORY_KIB",
	"GNVIPI_PASSWORD_ARGON2_ITERATIONS",
	"GNVIPI_PASSWORD_ARGON2_PARALLELISM",
	"GNVIPI_SMTP_HOST",
	"GNVIPI_SMTP_PORT",
	"GNVIPI_SMTP_USER",
	"GNVIPI_SMTP_PASSWORD",
	"GNVIPI_SMTP_FROM",
];

function containerEnv(env) {
	const out = {};
	for (const key of CONTAINER_ENV_KEYS) {
		const value = env[key];
		if (typeof value === "string" && value !== "") {
			out[key] = value;
		}
	}
	return out;
}

export class GatewayContainer extends DurableObject {
	constructor(ctx, env) {
		super(ctx, env);
		this.starting = undefined;
	}

	async fetch(request) {
		// Startup is shared across concurrent requests; a failed attempt is
		// retried by the next request.
		this.starting ??= this.startAndWaitForPort().finally(() => {
			this.starting = undefined;
		});
		await this.starting;

		const incoming = new URL(request.url);
		const publicHost = request.headers.get("host") || incoming.host;
		const forwarded = new Request(`http://container${incoming.pathname}${incoming.search}`, request);
		forwarded.headers.delete("host");
		forwarded.headers.set("x-forwarded-proto", "https");
		forwarded.headers.set("x-forwarded-host", publicHost);
		const clientIP = request.headers.get("cf-connecting-ip");
		if (clientIP) {
			forwarded.headers.set("x-forwarded-for", clientIP);
		}

		// Streaming responses (SSE) pass through untouched.
		return this.ctx.container.getTcpPort(PORT).fetch(forwarded);
	}

	async startAndWaitForPort() {
		const container = this.ctx.container;
		if (!container) {
			throw new Error("container runtime is not available");
		}
		if (!container.running) {
			container.start({
				image: container.images.base,
				instance: INSTANCE_TYPE,
				enableInternet: true,
				entrypoint: ["/usr/local/bin/serve", "-auto", "-addr", ":8080", "-auto-migrate"],
				env: containerEnv(this.env),
			});
		}
		await container.setInactivityTimeout(INACTIVITY_TIMEOUT_MS);

		const port = container.getTcpPort(PORT);
		for (let attempt = 0; attempt < READY_ATTEMPTS; attempt += 1) {
			try {
				const response = await port.fetch(`http://container${HEALTH_PATH}`, {
					signal: AbortSignal.timeout(1000),
				});
				await response.body?.cancel();
				if (response.ok) {
					return;
				}
			} catch {
				// The HTTP server is still starting; retry the readiness probe.
			}
			await scheduler.wait(READY_INTERVAL_MS);
		}
		throw new Error("gnvipi container did not become ready on port 8080");
	}
}

export default {
	async fetch(request, env) {
		return env.GATEWAY_CONTAINER.getByName("gateway").fetch(request);
	},
};