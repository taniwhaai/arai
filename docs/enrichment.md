# Rule enrichment

The three classification tiers and the per-rule (noenrich) opt-out.

## Enrichment

Three tiers of rule understanding, each more accurate:

```bash
arai scan                  # Tier 1: Built-in verb taxonomy (free, instant)
arai scan --enrich         # Tier 2: Sentence transformer model (local, ~80MB download)
arai scan --enrich-llm     # Tier 3a: LLM classification via CLI
arai scan --enrich-api     # Tier 3b: LLM classification via API (no CLI needed)
```

Tier 3 is optional. Arai enforces guardrails without an LLM: hooks never call
one, and neither does a plain `arai scan` or `arai init`.

To use tier 3, configure your LLM:
```bash
# Via CLI tool (shell-out)
ARAI_LLM_CMD="claude -p" arai scan --enrich-llm
ARAI_LLM_CMD="ollama run <model>" arai scan --enrich-llm

# Via API (any OpenAI-compatible endpoint): URL and model are both required
ARAI_API_URL=http://localhost:11434/v1 ARAI_API_MODEL=<model> arai scan --enrich-api
ARAI_API_URL=https://api.openai.com/v1 ARAI_API_MODEL=<model> ARAI_API_KEY=<key> arai scan --enrich-api

# Or in ~/.taniwha/arai/config.toml
[enrich]
llm_command = "claude -p"                 # for --enrich-llm
api_url = "https://api.openai.com/v1"     # for --enrich-api
model = "<model>"
api_key_env = "OPENAI_API_KEY"            # name of the env var, not the key
```

### Why there is no default API model or endpoint

Earlier versions fell back to OpenAI's `gpt-4o-mini` when only a key was set,
and to `llama3.1` when Ollama was running. Both fallbacks were removed:

- **Arai is a guardrails tool.** It should not depend on an LLM vendor, or pick
  one for you.
- **Enrichment sends out your rule text.** Where it goes should be your choice.
- **Model names expire.** A name built into a release stops working when the
  vendor retires the model, as OpenAI does with `gpt-4o-mini` on 14 January 2027.

### An LLM can't weaken a blocking rule

Classification decides which tool calls a rule is checked against, so a wrong
answer could switch a prohibition off. For blocking rules, `--enrich-llm` and
`--enrich-api` can therefore add coverage but not remove it, and Arai prints how
many rules kept their existing coverage. To narrow a blocking rule on purpose,
import a file you have reviewed with `arai scan --enrich-file <file>`.


## Per-rule enrichment opt-out — `(noenrich)`

`arai scan --enrich-llm` and `--enrich-api` send the full text of every
guardrail to whatever LLM you've configured (`ARAI_LLM_CMD` /
`ARAI_API_URL`). For most rules that's fine — they're already in
`CLAUDE.md`. But if a single rule mentions an internal codename you'd
rather not ship to a third-party endpoint, append `(noenrich)`:

```markdown
- Never deploy to internal-codename-cluster (noenrich)
```

The annotation is stripped from the rule body at parse time and stored
separately; the enrichment paths filter the rule out before building the
prompt. `(noenrich)` and `(expires …)` can appear together in either
order. To opt out globally, just don't pass `--enrich-llm` /
`--enrich-api` — neither runs by default.

Before each enrichment run Arai prints a one-line notice with the
resolved destination and a locality verdict (`local` / `REMOTE` /
`unknown locality`), plus the count of rules excluded via `(noenrich)`,
so you can see at a glance whether rule text is about to leave the
host.
