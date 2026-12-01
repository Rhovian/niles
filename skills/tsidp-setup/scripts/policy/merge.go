package main

import (
	"encoding/json"
	"fmt"
	"slices"
	"strings"

	"github.com/tailscale/hujson"
)

// The pinned HuJSON AST and Pack preserve existing literals, whitespace and
// comments. Prepending leaves each original rule's leading trivia attached.
func merge(current []byte, desired []grant) ([]byte, []string, error) {
	root, err := hujson.Parse(current)
	if err != nil {
		return nil, nil, err
	}
	object, ok := root.Value.(*hujson.Object)
	if !ok {
		return nil, nil, fmt.Errorf("policy must be a whole HuJSON object")
	}
	var grants *hujson.Array
	seen := make(map[string]bool)
	existing := make(map[string]bool)
	var broad []string
	for _, member := range object.Members {
		name := member.Name.Value.(hujson.Literal).String()
		key := strings.ToLower(name)
		if seen[key] {
			return nil, nil, fmt.Errorf("duplicate policy section %q", name)
		}
		seen[key] = true
		if key != "grants" && key != "acls" {
			continue
		}
		array, ok := member.Value.Value.(*hujson.Array)
		if !ok {
			return nil, nil, fmt.Errorf("%s must be an array", name)
		}
		if key == "grants" {
			grants = array
		}
		for i, element := range array.Elements {
			value, err := standardizedRule(element)
			if err != nil {
				return nil, nil, fmt.Errorf("%s[%d]: %w", name, i, err)
			}
			if wildcard(value) {
				broad = append(broad, fmt.Sprintf("%s[%d]", name, i))
			}
			if key == "grants" {
				canonical, err := json.Marshal(value)
				if err != nil {
					return nil, nil, err
				}
				existing[string(canonical)] = true
			}
		}
	}

	var added []hujson.Value
	for _, wanted := range desired {
		encoded, err := json.Marshal(wanted)
		if err != nil {
			return nil, nil, err
		}
		element, err := hujson.Parse(encoded)
		if err != nil {
			return nil, nil, err
		}
		value, err := standardizedRule(element)
		if err != nil {
			return nil, nil, err
		}
		canonical, err := json.Marshal(value)
		if err != nil {
			return nil, nil, err
		}
		if !existing[string(canonical)] {
			element.BeforeExtra = hujson.Extra("\n\t\t")
			added = append(added, element)
			existing[string(canonical)] = true
		}
	}
	if len(added) == 0 {
		return current, broad, nil
	}
	if grants == nil {
		grants = &hujson.Array{AfterExtra: hujson.Extra("\n\t")}
		name := hujson.Value{Value: hujson.String("grants"), BeforeExtra: hujson.Extra("\n\t")}
		value := hujson.Value{Value: grants, BeforeExtra: hujson.Extra(" ")}
		if len(object.Members) == 0 && len(object.AfterExtra) == 0 {
			object.AfterExtra = hujson.Extra("\n")
		}
		object.Members = append([]hujson.ObjectMember{{Name: name, Value: value}}, object.Members...)
	}
	if len(grants.Elements) == 0 && len(grants.AfterExtra) == 0 {
		grants.AfterExtra = hujson.Extra("\n\t")
	}
	grants.Elements = append(added, grants.Elements...)
	result := root.Pack()
	_, err = hujson.Parse(result)
	return result, broad, err
}

func standardizedRule(element hujson.Value) (map[string]any, error) {
	element = element.Clone()
	element.Standardize()
	var rule map[string]any
	decoder := json.NewDecoder(strings.NewReader(element.String()))
	decoder.UseNumber()
	if err := decoder.Decode(&rule); err != nil {
		return nil, err
	}
	if rule == nil {
		return nil, fmt.Errorf("expected a policy rule object")
	}
	for _, key := range []string{"src", "dst", "ip"} {
		sortStrings(rule, key)
	}
	app, _ := rule["app"].(map[string]any)
	rules, _ := app[capability].([]any)
	for _, raw := range rules {
		cap, _ := raw.(map[string]any)
		sortStrings(cap, "users")
		sortStrings(cap, "resources")
	}
	return rule, nil
}

func sortStrings(value map[string]any, key string) {
	items, _ := value[key].([]any)
	values := make([]string, len(items))
	for i, item := range items {
		var ok bool
		if values[i], ok = item.(string); !ok {
			return
		}
	}
	if len(values) > 0 {
		value[key] = unique(values)
	}
}

func wildcard(rule map[string]any) bool {
	for _, key := range []string{"src", "dst", "ip"} {
		values, _ := rule[key].([]string)
		if slices.ContainsFunc(values, func(s string) bool { return strings.Contains(s, "*") }) {
			return true
		}
	}
	app, _ := rule["app"].(map[string]any)
	rules, _ := app[capability].([]any)
	for _, raw := range rules {
		cap, _ := raw.(map[string]any)
		users, _ := cap["users"].([]string)
		resources, _ := cap["resources"].([]string)
		if slices.Contains(users, "*") || slices.Contains(resources, "*") {
			return true
		}
	}
	return false
}
