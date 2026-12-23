# Use a local model for shell help and coding

Your build report has a `duration_ms` column. PowerShell says it doesn't exist.
Let Intelligent Terminal send the failed command to your local model for a
suggested fix, then turn the fix into a function that finds slow build steps.

![PowerShell cannot find duration_ms. The local model identifies semicolons and totals 11,000 ms. PowerShell confirms 11000.](images/local-model-csv-check.png)

These excerpts show a direct request to `qwen3:0.6b` through Ollama's local
API and a check in PowerShell. The walkthrough below uses the agent pane
instead, with a model that supports coding tools.

Already connected a local model? [Try an automatic fix](#check-that-your-local-model-can-help).

## Connect a local model

Already running a model server? [Find its base URL and model ID](#find-your-model-id).
If you're starting with [Ollama on Windows](https://docs.ollama.com/windows),
one example is [Qwen 3.5 9B](https://ollama.com/library/qwen3.5:9b).
The download is about 7.6 GB. Skip it if you already have a suitable model.

```shell
ollama pull qwen3.5:9b
```

**Check the context window, not just the download size.** A model that handles
short chats can run out of room for coding tools. [Ollama recommends at least
64K tokens for agents](https://docs.ollama.com/context-length). A larger
window needs more memory. Run `ollama ps` while the model is loaded to see
the allocated context.

### Find your model ID

The servers below are examples, not a fixed list. You can use another server
that implements **OpenAI-compatible Chat Completions** (`POST /chat/completions`
relative to the API root). Choose a model and server that support
[streaming and tool calls](https://docs.github.com/en/copilot/how-tos/copilot-cli/customize-copilot/add-llm-models).
A Responses-only endpoint won't work with this setting.

| Server | Base URL |
| --- | --- |
| [Ollama](https://docs.ollama.com/openai) | `http://localhost:11434/v1` |
| [LM Studio](https://lmstudio.ai/docs/cli/serve/server-start) | `http://localhost:1234/v1` when the server is listening on port 1234 |
| [vLLM](https://docs.vllm.ai/en/stable/serving/online_serving/) or another compatible server | Use the server's API root, without the final `/chat/completions` |

For a keyless server, paste this into PowerShell and enter the **Base URL**
above. If the server requires a key or doesn't expose `/models`, use the ID
from its configuration instead.

```powershell
$url = (Read-Host 'Base URL').TrimEnd('/')
(Invoke-RestMethod "$url/models").data |
    Select-Object @{n='Base URL';e={$url}}, @{n='Model ID';e={$_.id}}
```

Example output:

```text
Base URL                  Model ID
--------                  --------
http://localhost:11434/v1 qwen3.5:9b
```

Use your own row, not the model's filename or display name. Avoid models
marked `:cloud` if you want local inference.

### Select the model in Intelligent Terminal

Intelligent Terminal has six built-in agents. **GitHub Copilot and OpenCode**
read the endpoint you enter here. If you use Claude Code, Codex, Gemini or
Antigravity, local model support depends on the agent's own configuration.
For example, [Ollama can launch Claude Code and Codex directly](#already-using-an-agent-cli).

1. In **Settings > Agents > Agent pane**, select **GitHub Copilot** or
   **OpenCode**. Expand **Custom endpoint or local model** and choose **Add endpoint**.
2. Paste the **Base URL** and **Model ID**. Leave **API key** blank for a
   keyless server. Choose **Add and Select**, then **Save**.
3. Press <kbd>Ctrl+Shift+.</kbd> to open the agent pane. Enter `/model`
   there and look for your model ID marked **(BYOK)**. Press **Esc** to return.

![Add custom endpoint with the Ollama base URL, the exact model ID qwen3.5:9b, and the optional API key left blank.](images/local-model-endpoint.png)

**Keep this exercise in the same pane:** a task
delegated to another tab can use a different model.

## Check that your local model can help

In **Settings > Agents > Error detection**, choose **Detect and fix errors**.
With [shell integration enabled](configuring-shell-integration-autofix.md#enabling-shell-integration),
run these two lines in PowerShell. The second command intentionally fails.

```powershell
$rows = 'name;duration_ms', 'build;4200', 'tests;6800'
$rows | ConvertFrom-Csv | Select-Object -ExpandProperty duration_ms -ErrorAction Stop | Measure-Object -Sum
```

When the command fails, Intelligent Terminal sends the error context to the
agent for a suggestion. You don't need to type a prompt. Open the agent pane
to review the suggestion, then run the corrected command in the same shell,
where `$rows` is still available. The report uses semicolons, so the fix
should add `-Delimiter ';'` to `ConvertFrom-Csv`. Expect **11,000 ms**.

To confirm the request stayed local, look for `POST /v1/chat/completions`
in your local server's log.

## Turn the fix into a reusable function

Continue in the same conversation:

> Write a PowerShell function named `Get-SlowStep` with parameters `-Rows`
> and `-ThresholdMs`. Return only the names of steps that took **more than**
> the threshold. Show me the function without running it.

Review the function and try it with the original report in the same shell:

```powershell
Get-SlowStep -Rows $rows -ThresholdMs 5000
```

This returns `tests`, the only step over five seconds.

## Already using an agent CLI?

For a quick chat without changing Terminal settings, use
[LM Studio's chat command](https://lmstudio.ai/docs/cli/local-models/chat) or run
[`ollama launch`](https://docs.ollama.com/integrations) to pick an agent.
You can also name one directly, for example:

```shell
ollama launch copilot
```

See the launcher instructions for [Copilot CLI](https://docs.ollama.com/integrations/copilot-cli),
[Claude Code](https://docs.ollama.com/integrations/claude-code),
[Codex](https://docs.ollama.com/integrations/codex) and
[OpenCode](https://docs.ollama.com/integrations/opencode). Launching a CLI
doesn't change the model selected in Terminal settings.

## Other setups

- **Another agent:** Configure its provider in the agent itself. If it supports
  ACP, see [how to add a custom agent](faq.md#4-can-i-use-a-custom-acp-compatible-agent-qwen-cline-goose-cursor-).
- **Hosted endpoint:** For [Azure OpenAI in Microsoft Foundry](https://learn.microsoft.com/azure/foundry/openai/api-version-lifecycle),
  use `https://YOUR-RESOURCE-NAME.openai.azure.com/openai/v1/`, the deployment
  name as **Model ID**, and the resource key if key authentication is enabled.
  The provider receives the prompt and included context and may charge for usage.
- **Authentication:** Enter provider keys only in **API key**. Terminal stores
  them in Windows Credential Manager. Agent sign-in is separate.
- **Switching back:** `/model` lists models in the current mode. To return
  from custom models (**BYOK**) to the agent's catalog, change **Model** in
  **Settings > Agents > Agent pane** and save.

## Troubleshoot a custom model connection

Settings messages come from Intelligent Terminal. Connection errors and HTTP
codes come from the agent or model server; the wording can vary.

| What you see | What to do |
| --- | --- |
| **API key missing. Remove and add this provider again.** | The saved key is missing from Windows Credential Manager. Remove the endpoint in **Settings > Agents**, add it again with the provider's key, and select it. |
| **[Agent] does not support custom OpenAI-compatible Chat Completions providers.** | Switch the agent pane to GitHub Copilot or OpenCode to use the saved endpoint, or [configure your agent's own provider](#already-using-an-agent-cli). |
| Connection refused or timed out | Start the model server and check the host and port in **Base URL**. For a keyless server with a model listing, retry the [model ID lookup](#find-your-model-id) from the same machine or WSL distro as the agent. |
| `401 Unauthorized` or `403 Forbidden` | Check that the provider key is valid and has access to the requested model or deployment. Enter it under **API key**; signing in to the agent won't replace it. |
| `404 Not Found` or model not found | Check the provider's error body. If the route is missing, verify that **Base URL** is the API root, without `/chat/completions`. If the model is missing, use the exact served model ID or deployment name. |
| `429 Too Many Requests` | Check the provider's error body. If it reports a rate limit, wait and retry; if it reports an exhausted quota, check the provider's usage limits. |
