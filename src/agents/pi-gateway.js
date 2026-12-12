import { appendFileSync, constants } from "node:fs";

// pi 1.7.0 docs/custom-provider.md and models-configuration.md. Keep the wire
// ID intact even when it contains an upstream provider prefix.
export default function (pi) {
  const { baseUrl, apiKey, id, thinking, levels, contextWindow, maxTokens, usage } = JSON.parse(process.env.NILES_PI_ROUTE);
  pi.registerProvider("niles", {
    baseUrl,
    api: "openai-responses",
    apiKey,
    models: [{
      id, name: id, reasoning: thinking, input: ["text"],
      contextWindow: contextWindow ?? 128000, maxTokens: maxTokens ?? 16384,
      thinkingLevelMap: levels, cost: {},
    }],
  });
  // pi-acp 0.0.34 reports only context occupancy. Capture the native counters
  // without moving pi's transcript out of its session/load search path.
  if (usage) pi.on("message_end", ({ message }) => {
    if (message.role !== "assistant" || !message.usage) return;
    const { input, output, cacheRead, cacheWrite } = message.usage;
    const row = [new Date(), { input, output, cacheRead, cacheWrite }, null];
    appendFileSync(usage, "\n" + JSON.stringify(row) + "\n", {
      flag: constants.O_WRONLY | constants.O_APPEND | constants.O_CREAT | constants.O_NOFOLLOW,
      mode: 0o600,
    });
  });
}
