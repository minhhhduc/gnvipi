package openaichat

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"strings"

	"github.com/minhhhduc/gnvipi/internal/gateway/adapter"
	"github.com/minhhhduc/gnvipi/internal/gateway/ir"
	"github.com/minhhhduc/gnvipi/internal/gateway/outbound"
)

func (a *Adapter) BuildRequest(ctx context.Context, request *ir.Request, target adapter.Target) (*http.Request, error) {
	if request == nil {
		return nil, invalid("OpenAI Chat request is required")
	}
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	if len(request.Messages) == 0 {
		return nil, invalid("OpenAI Chat requires at least one message")
	}
	instructionRole := a.InstructionRole
	if instructionRole == "" {
		instructionRole = ir.InstructionSystem
	}
	if instructionRole != ir.InstructionSystem && instructionRole != ir.InstructionDeveloper {
		return nil, invalid(fmt.Sprintf("OpenAI Chat instruction role %q is invalid", instructionRole))
	}
	messages, err := encodeMessages(request, instructionRole)
	if err != nil {
		return nil, err
	}
	fields, err := outbound.ExtensionFields(request.Extensions, normalizedRequestField)
	if err != nil {
		return nil, invalid(err.Error())
	}
	fields["messages"] = messages
	fields["stream"] = request.Stream
	if len(request.Tools) != 0 {
		tools := make([]map[string]any, 0, len(request.Tools))
		for _, t := range request.Tools {
			fn := map[string]any{"name": t.Name}
			if t.Description != "" {
				fn["description"] = t.Description
			}
			if len(t.Schema) != 0 {
				fn["parameters"] = outbound.NormalizeToolSchema(t.Schema)
			}
			tools = append(tools, map[string]any{
				"type":     "function",
				"function": fn,
			})
		}
		fields["tools"] = tools
	}
	if request.ToolChoice != nil {
		switch request.ToolChoice.Mode {
		case ir.ToolChoiceAuto:
			fields["tool_choice"] = "auto"
		case ir.ToolChoiceNone:
			fields["tool_choice"] = "none"
		case ir.ToolChoiceAny:
			fields["tool_choice"] = "required"
		case ir.ToolChoiceTool:
			if request.ToolChoice.Name == "" {
				return nil, invalid("OpenAI Chat tool_choice mode tool requires a function name")
			}
			fields["tool_choice"] = map[string]any{
				"type":     "function",
				"function": map[string]any{"name": request.ToolChoice.Name},
			}
		default:
			return nil, invalid(fmt.Sprintf("OpenAI Chat tool_choice mode %q is unsupported", request.ToolChoice.Mode))
		}
	}
	if request.ParallelToolCalls != nil {
		fields["parallel_tool_calls"] = *request.ParallelToolCalls
	} else if request.ToolChoice != nil && request.ToolChoice.DisableParallelToolUse != nil {
		fields["parallel_tool_calls"] = !*request.ToolChoice.DisableParallelToolUse
	}
	if request.Sampling.Temperature != nil {
		fields["temperature"] = *request.Sampling.Temperature
	}
	if request.Sampling.TopP != nil {
		fields["top_p"] = *request.Sampling.TopP
	}
	if request.Sampling.TopK != nil {
		fields["top_k"] = *request.Sampling.TopK
	}
	if len(request.Sampling.Stop) != 0 {
		fields["stop"] = request.Sampling.Stop
	}
	if request.Sampling.MaxOutputTokens != nil {
		if *request.Sampling.MaxOutputTokens < 0 {
			return nil, invalid("OpenAI Chat max output tokens must be non-negative")
		}
		name := "max_tokens"
		if a.UseMaxCompletionTokens {
			name = "max_completion_tokens"
		}
		fields[name] = *request.Sampling.MaxOutputTokens
	}
	if request.Sampling.Seed != nil {
		fields["seed"] = *request.Sampling.Seed
	}
	if request.StreamIncludeUsage {
		if !request.Stream {
			return nil, invalid("OpenAI Chat stream usage requires stream=true")
		}
		fields["stream_options"] = map[string]any{"include_usage": true}
	}
	if request.ResponseFormat != nil {
		format, err := encodeResponseFormat(request.ResponseFormat)
		if err != nil {
			return nil, err
		}
		fields["response_format"] = format
	}
	effort := request.GetReasoningEffort()
	if effort != "" {
		fields["reasoning_effort"] = string(effort)
	}
	if request.Metadata != nil {
		fields["user"] = outbound.OpenAIUserID(request.Metadata.UserID)
	}
	return outbound.NewJSONRequest(ctx, target, "/chat/completions", fields)
}

func normalizedRequestField(name string) bool {
	return outbound.ProtocolField(name)
}

type chatMessage struct {
	Role             string         `json:"role"`
	Content          any            `json:"content"`
	ReasoningContent string         `json:"reasoning_content,omitempty"`
	ToolCalls        []chatToolCall `json:"tool_calls,omitempty"`
	ToolCallID       string         `json:"tool_call_id,omitempty"`
}

type chatToolCall struct {
	ID       string           `json:"id"`
	Type     string           `json:"type"`
	Function chatToolFunction `json:"function"`
}

type chatToolFunction struct {
	Name      string `json:"name"`
	Arguments string `json:"arguments"`
}

type chatContentPart struct {
	Type     string        `json:"type"`
	Text     *string       `json:"text,omitempty"`
	ImageURL *chatImageURL `json:"image_url,omitempty"`
}

type chatImageURL struct {
	URL string `json:"url"`
}

func encodeMessages(request *ir.Request, instructionRole ir.InstructionRole) ([]chatMessage, error) {
	messages := make([]chatMessage, 0, len(request.Instructions)+len(request.Messages))
	for i, instruction := range request.Instructions {
		content, err := encodeVisibleContent(instruction.Content, false)
		if err != nil {
			return nil, invalid(fmt.Sprintf("OpenAI Chat instruction %d: %s", i, err))
		}
		if content == nil {
			return nil, invalid(fmt.Sprintf("OpenAI Chat instruction %d has no text content", i))
		}
		messages = append(messages, chatMessage{Role: string(instructionRole), Content: content})
	}
	for i := range request.Messages {
		encodedList, err := encodeMessage(&request.Messages[i])
		if err != nil {
			return nil, invalid(fmt.Sprintf("OpenAI Chat message %d: %s", i, err))
		}
		for _, enc := range encodedList {
			if len(messages) > 0 && messages[len(messages)-1].Role == "assistant" && enc.Role == "assistant" {
				prev := &messages[len(messages)-1]
				prev.ToolCalls = append(prev.ToolCalls, enc.ToolCalls...)
				prev.Content = coalesceContent(prev.Content, enc.Content)
				if enc.ReasoningContent != "" {
					if prev.ReasoningContent != "" {
						prev.ReasoningContent += "\n" + enc.ReasoningContent
					} else {
						prev.ReasoningContent = enc.ReasoningContent
					}
				}
			} else {
				messages = append(messages, enc)
			}
		}
	}
	if len(messages) == 0 {
		return nil, invalid("at least one message with content is required")
	}
	return reorderToolResults(messages), nil
}

// reorderToolResults moves a tool result back next to the assistant turn that
// issued its call. OpenAI Chat requires every "tool" message to directly
// follow the assistant message holding the matching tool_call; the Responses
// API has no such rule, so a valid Responses history can list results after an
// unrelated user or a later function_call (issue #454). Results with no owning
// call, and results already adjacent to it, keep their place.
func reorderToolResults(messages []chatMessage) []chatMessage {
	owner := make(map[string]int)
	for i := range messages {
		if messages[i].Role != string(ir.RoleAssistant) {
			continue
		}
		for _, call := range messages[i].ToolCalls {
			owner[call.ID] = i
		}
	}
	displaced := make(map[int]int)
	for i := range messages {
		if messages[i].Role != string(ir.RoleTool) {
			continue
		}
		issued, ok := owner[messages[i].ToolCallID]
		if !ok || issued >= i {
			continue
		}
		for j := issued + 1; j < i; j++ {
			if messages[j].Role != string(ir.RoleTool) {
				displaced[i] = issued
				break
			}
		}
	}
	if len(displaced) == 0 {
		return messages
	}
	ordered := make([]chatMessage, 0, len(messages))
	for i := range messages {
		if _, moved := displaced[i]; moved {
			continue
		}
		ordered = append(ordered, messages[i])
		for j := range messages {
			if issued, moved := displaced[j]; moved && issued == i {
				ordered = append(ordered, messages[j])
			}
		}
	}
	return ordered
}

func encodeMessage(message *ir.Message) ([]chatMessage, error) {
	switch message.Role {
	case ir.RoleUser:
		content, err := encodeVisibleContent(message.Content, true)
		if err != nil {
			return nil, err
		}
		if content == nil {
			return nil, fmt.Errorf("user message has no content")
		}
		return []chatMessage{{Role: string(ir.RoleUser), Content: content}}, nil
	case ir.RoleSystem, ir.RoleDeveloper:
		content, err := encodeVisibleContent(message.Content, false)
		if err != nil {
			return nil, err
		}
		if content == nil {
			return nil, nil
		}
		return []chatMessage{{Role: string(message.Role), Content: content}}, nil
	case ir.RoleAssistant:
		encoded := chatMessage{Role: string(ir.RoleAssistant)}
		visible := make([]ir.Block, 0, len(message.Content))
		var reasoning bytes.Buffer
		for _, block := range message.Content {
			switch block.Type {
			case ir.BlockText:
				visible = append(visible, block)
			case ir.BlockReasoning:
				if block.Reasoning == nil {
					return nil, fmt.Errorf("reasoning block has no payload")
				}
				reasoning.WriteString(block.Reasoning.Content)
			case ir.BlockToolUse:
				if block.ToolUse == nil || block.ToolUse.ID == "" || block.ToolUse.Name == "" {
					return nil, fmt.Errorf("tool use requires an ID and name")
				}
				arguments, err := encodeToolArguments(block.ToolUse.Input)
				if err != nil {
					return nil, err
				}
				encoded.ToolCalls = append(encoded.ToolCalls, chatToolCall{ID: block.ToolUse.ID, Type: "function", Function: chatToolFunction{Name: block.ToolUse.Name, Arguments: arguments}})
			default:
				return nil, fmt.Errorf("block type %q is not valid assistant content", block.Type)
			}
		}
		content, err := encodeVisibleContent(visible, false)
		if err != nil {
			return nil, err
		}
		// A turn that holds nothing but reasoning has no answer to reply to, so
		// it is skipped instead of failing the request; blank or unsigned
		// thinking is the usual cause in a translated history (issue #457).
		if content == nil && len(encoded.ToolCalls) == 0 {
			return nil, nil
		}
		if content == nil {
			content = ""
		}
		encoded.Content = content
		if reasoningText := reasoning.String(); strings.TrimSpace(reasoningText) != "" {
			encoded.ReasoningContent = reasoningText
		}
		return []chatMessage{encoded}, nil
	case ir.RoleTool:
		if len(message.Content) == 0 {
			return nil, fmt.Errorf("tool message requires at least one tool result")
		}
		out := make([]chatMessage, 0, len(message.Content))
		var rescued []ir.Block
		var rescuedCalls []string
		for _, block := range message.Content {
			if block.Type != ir.BlockToolResult || block.ToolResult == nil {
				return nil, fmt.Errorf("tool message content must be tool results")
			}
			result := block.ToolResult
			if result.ToolUseID == "" {
				return nil, fmt.Errorf("tool result requires a tool call ID")
			}
			content, images, err := encodeToolResultContent(result.Content)
			if err != nil {
				return nil, err
			}
			if content == nil {
				content = ""
			}
			out = append(out, chatMessage{
				Role:       string(ir.RoleTool),
				Content:    content,
				ToolCallID: result.ToolUseID,
			})
			if len(images) > 0 {
				rescued = append(rescued, images...)
				rescuedCalls = append(rescuedCalls, result.ToolUseID)
			}
		}
		if len(rescued) > 0 {
			// OpenAI Chat accepts image parts only in a user message, so the
			// images a tool returned follow its tool messages, named with the
			// call they came from, instead of failing the whole request.
			note := ir.NewTextBlock(fmt.Sprintf("Images returned by tool call(s) %s:", strings.Join(rescuedCalls, ", ")))
			content, err := encodeVisibleContent(append([]ir.Block{note}, rescued...), true)
			if err != nil {
				return nil, err
			}
			out = append(out, chatMessage{Role: string(ir.RoleUser), Content: content})
		}
		return out, nil
	default:
		return nil, fmt.Errorf("role %q is unsupported", message.Role)
	}
}

// encodeToolResultContent encodes one tool result. Chat tool messages carry
// text only, so images are extracted here and returned to the caller, which
// re-delivers them in a user message. A marker keeps each image's place and
// media type visible in the tool text.
func encodeToolResultContent(blocks []ir.Block) (any, []ir.Block, error) {
	hasImage := false
	for _, block := range blocks {
		if block.Type == ir.BlockImage {
			hasImage = true
			break
		}
	}
	if !hasImage {
		content, err := encodeVisibleContent(blocks, false)
		return content, nil, err
	}
	var text strings.Builder
	images := make([]ir.Block, 0, len(blocks))
	for _, block := range blocks {
		switch block.Type {
		case ir.BlockText:
			if text.Len() > 0 {
				text.WriteString("\n")
			}
			text.WriteString(block.Text)
		case ir.BlockImage:
			if text.Len() > 0 {
				text.WriteString("\n")
			}
			mediaType := "image"
			if block.Image != nil && block.Image.MediaType != "" {
				mediaType = block.Image.MediaType
			}
			text.WriteString("[image: " + mediaType + "]")
			images = append(images, block)
		default:
			return nil, nil, fmt.Errorf("block type %q is not visible content", block.Type)
		}
	}
	return text.String(), images, nil
}

func encodeVisibleContent(blocks []ir.Block, allowImages bool) (any, error) {
	if len(blocks) == 0 {
		return nil, nil
	}
	if len(blocks) == 1 && blocks[0].Type == ir.BlockText {
		return blocks[0].Text, nil
	}
	parts := make([]chatContentPart, 0, len(blocks))
	for _, block := range blocks {
		switch block.Type {
		case ir.BlockText:
			text := block.Text
			parts = append(parts, chatContentPart{Type: "text", Text: &text})
		case ir.BlockImage:
			if !allowImages {
				return nil, fmt.Errorf("image content is not valid for this role")
			}
			if block.Image == nil {
				return nil, fmt.Errorf("image requires exactly one URL or base64 payload")
			}
			base64Data := block.Image.Base64Data()
			if (block.Image.URL == "") == (base64Data == "") {
				return nil, fmt.Errorf("image requires exactly one URL or base64 payload")
			}
			url := block.Image.URL
			if base64Data != "" {
				if block.Image.MediaType == "" {
					return nil, fmt.Errorf("base64 image requires a media type")
				}
				url = "data:" + block.Image.MediaType + ";base64," + base64Data
			}
			parts = append(parts, chatContentPart{Type: "image_url", ImageURL: &chatImageURL{URL: url}})
		default:
			return nil, fmt.Errorf("block type %q is not visible content", block.Type)
		}
	}
	return parts, nil
}

func encodeToolArguments(input json.RawMessage) (string, error) {
	input = bytes.TrimSpace(input)
	if len(input) == 0 {
		return "{}", nil
	}
	if !json.Valid(input) {
		return "", fmt.Errorf("tool arguments contain invalid JSON")
	}
	if input[0] == '"' {
		var text string
		if err := json.Unmarshal(input, &text); err == nil {
			// Parameterless calls replay as arguments "" (or a JSON string
			// wrapping it); Chat wants an object.
			if strings.TrimSpace(text) == "" {
				return "{}", nil
			}
			return text, nil
		}
	}
	return string(input), nil
}

func coalesceContent(prev, enc any) any {
	if prev == "" {
		return enc
	}
	if enc == "" {
		return prev
	}
	if prev == nil {
		return enc
	}
	if enc == nil {
		return prev
	}
	prevStr, ok1 := prev.(string)
	encStr, ok2 := enc.(string)
	if ok1 && ok2 {
		return prevStr + "\n" + encStr
	}
	prevParts := toContentParts(prev)
	encParts := toContentParts(enc)
	merged := make([]chatContentPart, 0, len(prevParts)+len(encParts))
	merged = append(merged, prevParts...)
	merged = append(merged, encParts...)
	return merged
}

func toContentParts(content any) []chatContentPart {
	switch c := content.(type) {
	case string:
		s := c
		return []chatContentPart{{Type: "text", Text: &s}}
	case []chatContentPart:
		return c
	default:
		return nil
	}
}

func encodeResponseFormat(format *ir.ResponseFormat) (any, error) {
	switch format.Type {
	case ir.ResponseFormatText, ir.ResponseFormatJSONObject:
		return map[string]any{"type": format.Type}, nil
	case ir.ResponseFormatJSONSchema:
		if format.JSONSchema == nil || format.JSONSchema.Name == "" {
			return nil, invalid("OpenAI Chat JSON schema format requires a name")
		}
		if raw := bytes.TrimSpace(format.JSONSchema.Schema); len(raw) == 0 || raw[0] != '{' || !json.Valid(raw) {
			return nil, invalid("OpenAI Chat JSON schema must be a JSON object")
		}
		return map[string]any{"type": format.Type, "json_schema": map[string]any{
			"name": format.JSONSchema.Name, "strict": format.JSONSchema.Strict, "schema": format.JSONSchema.Schema,
		}}, nil
	default:
		return nil, invalid(fmt.Sprintf("OpenAI Chat response format %q is unsupported", format.Type))
	}
}
