# /chat/completions response fixtures

These are hand-written, shortened examples based on provider docs and known behaviour, not captured traffic. Record a few real responses from each provider you target and add them to your tests.

## A. Non-streaming

### A1. Plain text
```json
{"id":"chatcmpl-1","object":"chat.completion","created":1790000000,"model":"m",
 "choices":[{"index":0,"message":{"role":"assistant","content":"Hello!","refusal":null},"logprobs":null,"finish_reason":"stop"}],
 "usage":{"prompt_tokens":9,"completion_tokens":2,"total_tokens":11},
 "system_fingerprint":"fp_abc"}
```

### A2. Parallel tool calls (`arguments` is a JSON *string*)
```json
{"id":"chatcmpl-2","object":"chat.completion","model":"m",
 "choices":[{"index":0,"message":{"role":"assistant","content":null,"tool_calls":[
   {"id":"call_a","type":"function","function":{"name":"get_weather","arguments":"{\"city\":\"Kochi\"}"}},
   {"id":"call_b","type":"function","function":{"name":"get_time","arguments":"{}"}}
 ]},"finish_reason":"tool_calls"}]}
```

### A3. Lenient case: object arguments, no id or type, "stop" despite a tool call
```json
{"model":"m","choices":[{"index":0,"message":{"role":"assistant","content":"",
 "tool_calls":[{"function":{"name":"get_weather","arguments":{"city":"Kochi"}}}]},
 "finish_reason":"stop"}]}
```

### A4. Legacy `function_call`
```json
{"choices":[{"index":0,"message":{"role":"assistant","content":null,
 "function_call":{"name":"get_weather","arguments":"{\"city\":\"Kochi\"}"}},"finish_reason":"function_call"}]}
```

### A5. `reasoning_content` (DeepSeek, older vLLM) with cache usage
```json
{"choices":[{"index":0,"message":{"role":"assistant","reasoning_content":"2+2 is 4.","content":"4"},"finish_reason":"stop"}],
 "usage":{"prompt_tokens":7,"completion_tokens":11,"total_tokens":18,
  "prompt_tokens_details":{"cached_tokens":0},"prompt_cache_hit_tokens":0,"prompt_cache_miss_tokens":7,
  "completion_tokens_details":{"reasoning_tokens":8}}}
```

### A6. `reasoning` (current vLLM, OpenRouter), optionally with `reasoning_details`
```json
{"choices":[{"index":0,"message":{"role":"assistant","content":"4","reasoning":"2+2 is 4.",
 "reasoning_details":[{"type":"reasoning.text","text":"2+2 is 4.","index":0}]},"finish_reason":"stop"}]}
```

### A7. Content as typed parts (Mistral reasoning)
```json
{"choices":[{"index":0,"message":{"role":"assistant","tool_calls":null,"content":[
 {"type":"thinking","thinking":[{"type":"text","text":"2+2 is 4."}]},
 {"type":"text","text":"4"}]},"finish_reason":"stop"}]}
```

### A8. Inline think tags (local servers without a reasoning parser)
```json
{"choices":[{"index":0,"message":{"role":"assistant","content":"<think>\n2+2 is 4.\n</think>\n\n4"},"finish_reason":"stop"}]}
```

### A9. Refusal
```json
{"choices":[{"index":0,"message":{"role":"assistant","content":null,"refusal":"I can't help with that."},"finish_reason":"stop"}]}
```

### A10. Truncated: reasoning used the whole budget
```json
{"choices":[{"index":0,"message":{"role":"assistant","content":""},"finish_reason":"length"}],
 "usage":{"prompt_tokens":20,"completion_tokens":64,"total_tokens":84,"completion_tokens_details":{"reasoning_tokens":64}}}
```

### A11. Content filtered
```json
{"choices":[{"index":0,"message":{"role":"assistant","content":null},"finish_reason":"content_filter"}]}
```

### A12. Error shapes (check the HTTP status, but also the body)
```json
{"error":{"message":"Invalid API key","type":"invalid_request_error","param":null,"code":"invalid_api_key"}}
```
```json
{"error":{"message":"Rate limited","code":429,"metadata":{"error_type":"rate_limit_exceeded"}}}
```
```json
{"error":"model 'foo' not found"}
```
```json
{"object":"error","message":"Context too long","type":"BadRequestError","code":400}
```
```json
{"detail":"Not Found"}
```
A proxy may also return HTML or plain text.

## B. Streaming (SSE)

### B1. Text, with a separate usage chunk (`stream_options.include_usage`)
```text
data: {"id":"c1","object":"chat.completion.chunk","model":"m","choices":[{"index":0,"delta":{"role":"assistant","content":""},"finish_reason":null}],"usage":null}

data: {"id":"c1","choices":[{"index":0,"delta":{"content":"Hel"},"finish_reason":null}],"usage":null}

data: {"id":"c1","choices":[{"index":0,"delta":{"content":"lo!"},"finish_reason":null}],"usage":null}

data: {"id":"c1","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":null}

data: {"id":"c1","choices":[],"usage":{"prompt_tokens":9,"completion_tokens":2,"total_tokens":11}}

data: [DONE]

```

### B2. Usage on the finishing chunk (DeepSeek)
```text
data: {"choices":[{"index":0,"delta":{"content":"Hi"},"finish_reason":null}],"usage":null}

data: {"choices":[{"index":0,"delta":{"content":""},"finish_reason":"stop"}],"usage":{"prompt_tokens":7,"completion_tokens":1,"total_tokens":8}}

data: [DONE]

```

### B3. Fragmented, interleaved tool calls (join by `index`)
```text
data: {"choices":[{"index":0,"delta":{"role":"assistant","content":null,"tool_calls":[{"index":0,"id":"call_a","type":"function","function":{"name":"get_weather","arguments":""}}]}}]}

data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"ci"}}]}}]}

data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"id":"call_b","type":"function","function":{"name":"get_time","arguments":""}}]}}]}

data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"ty\":\"Kochi\"}"}}]}}]}

data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"function":{"arguments":"{}"}}]}}]}

data: {"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}

data: [DONE]

```

### B4. Lenient case: whole tool calls, no `index`
```text
data: {"choices":[{"index":0,"delta":{"tool_calls":[{"id":"call_a","type":"function","function":{"name":"get_time","arguments":"{}"}}]},"finish_reason":null}]}

data: {"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}

data: [DONE]

```

### B5. Reasoning, then content
```text
data: {"choices":[{"index":0,"delta":{"role":"assistant","reasoning_content":"2+2 "}}]}

data: {"choices":[{"index":0,"delta":{"reasoning":"is 4."}}]}

data: {"choices":[{"index":0,"delta":{"content":"4"}}]}

data: {"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}

data: [DONE]

```
The two field names are mixed here only to exercise both paths.

### B6. Content changes type mid-stream (Mistral)
```text
data: {"choices":[{"index":0,"delta":{"content":[{"type":"thinking","thinking":[{"type":"text","text":"2+2 is "}]}]}}]}

data: {"choices":[{"index":0,"delta":{"content":[{"type":"thinking","thinking":[{"type":"text","text":"4."}]},{"type":"text","text":"It's "}]}}]}

data: {"choices":[{"index":0,"delta":{"content":"4."},"finish_reason":"stop"}]}

data: [DONE]

```

### B7. Think tags split across chunks
```text
data: {"choices":[{"index":0,"delta":{"content":"<thi"}}]}

data: {"choices":[{"index":0,"delta":{"content":"nk>hmm</th"}}]}

data: {"choices":[{"index":0,"delta":{"content":"ink>4"},"finish_reason":"stop"}]}

data: [DONE]

```

### B8. Keep-alive comments, no space after `data:`, no `[DONE]`
```text
: OPENROUTER PROCESSING

data:{"choices":[{"index":0,"delta":{"content":"Hi"}}]}

: ping

data:{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}

```

### B9. Mid-stream error (HTTP status is already 200)
```text
data: {"choices":[{"index":0,"delta":{"content":"Partial"}}]}

data: {"id":"c9","error":{"code":"server_error","message":"Provider disconnected"},"choices":[{"index":0,"delta":{"content":""},"finish_reason":"error"}]}

```

### B10. Leading chunk with empty `choices` (Azure content filtering)
```text
data: {"id":"","choices":[],"prompt_filter_results":[{"prompt_index":0,"content_filter_results":{}}]}

data: {"choices":[{"index":0,"delta":{"content":"Hi"},"finish_reason":"stop"}]}

data: [DONE]

```

### B11. Dropped connection (must be reported as incomplete)
```text
data: {"choices":[{"index":0,"delta":{"content":"Hel"}}]}

```

## C. Parser rules

1. Make nearly every field optional and ignore unknown ones.
2. Frame SSE first: buffer bytes, accept `\n` or `\r\n`, skip `:` comments, join multiple `data:` lines of one event, dispatch on the blank line. A network read can split a line or a UTF-8 character.
3. Check for `error` before reading `choices`.
4. Accept `content` as null, a string or an array of parts.
5. Read reasoning from `reasoning_content`, `reasoning`, or thinking parts. If two fields carry the same text, take only one.
6. Key tool calls by `(choice index, tool index)`. Without a tool index, use `id`; a new `id` or name starts a new call. Generate an id if none arrives.
7. Set `id` and `name` once; append `arguments`. Parse the JSON only when the call is complete.
8. If any tool call exists and the stream finished normally, treat it as a tool turn even if `finish_reason` says `stop`. Never run tools after `length`, `error` or a dropped stream.
9. Keep unknown `finish_reason` values instead of failing.
10. `usage` can be absent, null, on the finishing chunk, or in its own chunk. Keep the last non-null one.
11. A stream is complete if you saw a `finish_reason`; `[DONE]` alone or EOF alone should not decide success.
12. If you send history back, preserve the reasoning fields the provider requires, including `reasoning_details`, unchanged.

A clean design is one accumulator fed by deltas. A non-streaming response is then a single delta that contains everything.