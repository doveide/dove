# Third-party code in dove-llm

## oh-my-pi

dove-llm's provider catalog (`src/catalog/{spec,cost}.rs`,
`src/catalog/providers.json`, `scripts/gen_providers.mjs`), its login
engines and hooks (`src/auth/`), the wire protocols of the
providers it lists (`src/providers/`), its HTTP error handling (`src/http.rs`)
and its web search backends (`src/search/`) are ported from oh-my-pi,
<https://github.com/can1357/oh-my-pi>, at commit `be96cff`. In detail:

- **Catalog**: the catalog rules (`packages/catalog/src/compat/rules/**`,
  `rules.json`, `models.json`); the cost math (`src/catalog/cost.rs`) from
  `packages/catalog/src/models.ts`.
- **Login engines** (`src/auth/{common,api_key,oauth,oauth_code,device,refresh,engine}.rs`):
  `packages/ai/src/registry/engine/{common,api-key,oauth-code,device-code,refresh}.ts`
  and `registry/oauth/callback-server.ts`. The custom-scheme OAuth callback
  receiver (now `crates/dove-os/src/ipc/scheme`) ports the native one,
  `crates/pi-natives/src/oauth_callback/**`.
- **Login hooks** (`src/auth/hooks/`): `packages/ai/src/registry/oauth/**`
  and `registry/hooks/**`, among them `{device-code,kimi,muse-code,xai-oauth,
  factory-droid,github-copilot,openai-codex,anthropic}.ts`,
  `{google-gemini-cli,google-antigravity,google-oauth-shared}.ts`,
  `registry/{aws,hooks/env}.ts`, `utils/{aws-profile,foundry,anthropic-auth}.ts` and
  `providers/anthropic-{state,headers}.ts` (Foundry). oh-my-pi notes
  that its xAI device authorization and token refresh were adapted from
  NousResearch/hermes-agent (MIT).
- **Wires** (`src/providers/`): `packages/ai/src/providers/**` with
  `packages/catalog/src/wire/**` and `packages/catalog/src/discovery/**`:
  - GitHub Copilot's request shaping (`copilot.rs`):
    `providers/github-copilot-headers.ts`, `wire/github-copilot.ts`.
  - Factory Droid (`factory_droid.rs`): `providers/factory-droid.ts`,
    `factory-droid/gemini.ts`, `wire/factory-droid.ts` and the dialect rules
    of `rules/providers/factory-droid.kdl`; its registry
    (`factory_droid.json`) is generated from the KDL roster, axes and
    `rules/runtime/behavior.kdl` api-routes by `scripts/gen_factory_droid.mjs`.
  - Google Cloud, AWS and Azure
    (`{code_assist,vertex,bedrock,bedrock_mantle,eventstream,azure_responses}.rs`):
    `providers/{google-gemini-cli,google-shared,google-vertex,google-auth,
    amazon-bedrock,bedrock-mantle,aws-eventstream,aws-sigv4,aws-credentials,
    azure-openai-responses}.ts`, `wire/gemini-headers.ts`.
  - GitLab Duo Agent (`gitlab_duo_agent/`): `providers/gitlab-duo-workflow.ts`,
    `discovery/gitlab-duo-workflow.ts`.
  - Cursor (`cursor/`): `providers/cursor.ts`, its `cursor/` helpers,
    `agent.proto` field numbers and `discovery/cursor.ts`.
  - Devin (`devin/`): `providers/devin.ts`, `wire/{devin,devin-proto}.ts`
    and the field numbers of `discovery/devin-proto.ts`.
  - Shared stream handling (`mod.rs`, `deepseek_dsml.rs`, `loop_guard.rs`)
    and `src/http.rs`: `utils/{thinking-loop,stream-markup-healing,dsml-leak,
    idle-iterator}.ts`, `dialect/deepseek.ts` and `error/flags.ts`.
- **Web search** (`src/search/engines.rs`, `src/search/engines/`): the
  Parallel, Exa, Kagi and Tavily backends,
  `packages/coding-agent/src/web/search/providers/{parallel,exa,kagi,tavily,base,utils}.ts`,
  `web/{parallel,kagi}.ts` and `web/search/{utils,provider}.ts`, with the
  key preference order from `rules/runtime/behavior.kdl`'s `web` role defaults.

```
MIT License

Copyright (c) 2025 Mario Zechner
Copyright (c) 2025-2026 Can Bölük
Copyright (c) 2026 Stencil Labs, Inc.

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```
