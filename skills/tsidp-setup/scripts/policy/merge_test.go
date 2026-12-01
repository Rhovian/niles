package main

import (
	"bytes"
	"reflect"
	"testing"
)

func TestPolicyMerge(t *testing.T) {
	const origin = "https://relay.example.test:8443"
	admin := "admin@example.test"
	a, b := "a@example.test", "b@example.test"
	s := selection{
		Issuer: "100.64.0.8", Operator: admin, PWA: origin, Relay: "100.64.0.9",
		Hosts: []host{
			{Backend: "tag:desktop", Resource: origin + "/h/desk/api", Users: []string{b}},
			{Backend: "100.64.0.9", Resource: origin + "/h/relay/api", Users: []string{a}},
		},
	}
	desired, err := s.grants()
	if err != nil {
		t.Fatal(err)
	}
	want := []grant{
		{Src: []string{admin}, Dst: []string{s.Issuer}, App: map[string][]tsidpRule{capability: {{Admin: true}}}},
		{Src: []string{b}, Dst: []string{s.Issuer}, App: map[string][]tsidpRule{capability: {{Users: []string{b}, Resources: []string{s.Hosts[0].Resource}}}}},
		{Src: []string{a}, Dst: []string{s.Issuer}, App: map[string][]tsidpRule{capability: {{Users: []string{a}, Resources: []string{s.Hosts[1].Resource}}}}},
		{Src: []string{"100.64.0.9", a, admin, b, "tag:desktop"}, Dst: []string{s.Issuer}, IP: []string{"tcp:443"}},
		{Src: []string{a, b}, Dst: []string{s.Relay}, IP: []string{"tcp:8443"}},
	}
	if !reflect.DeepEqual(desired, want) {
		t.Fatalf("scoped grants = %+v", desired)
	}
	for _, tc := range []struct {
		name, original, preserved string
		broad                     []string
	}{
		{"allow all", "{\n\"grants\":[ /* all */ {\"src\":[\"*\"],\"dst\":[\"*\"],\"ip\":[\"*\"]}, ],\n}\n",
			" /* all */ {\"src\":[\"*\"],\"dst\":[\"*\"],\"ip\":[\"*\"]}, ],\n}\n", []string{"grants[0]"}},
		{"custom", "// file header\n{\n// ssh explanation\n\"ssh\":[],\n\"tagOwners\":{\"tag:desktop\":[\"admin@example.test\"]},\n\"tests\":[], // footer\n}\n",
			"\n// ssh explanation\n\"ssh\":[],\n\"tagOwners\":{\"tag:desktop\":[\"admin@example.test\"]},\n\"tests\":[], // footer\n}\n", nil},
	} {
		t.Run(tc.name, func(t *testing.T) {
			start := []byte(tc.original)
			merged, broad, err := merge(start, desired)
			if err != nil || bytes.Equal(start, merged) || !bytes.HasSuffix(merged, []byte(tc.preserved)) || !reflect.DeepEqual(broad, tc.broad) {
				t.Fatalf("merge did not preserve original policy or report wildcards: %v, %v\n%s", err, broad, merged)
			}
			for _, added := range []string{"allow_admin_ui", s.Hosts[0].Resource, s.Hosts[1].Resource, "tcp:8443"} {
				if !bytes.Contains(merged, []byte(added)) {
					t.Fatalf("merge dropped %s", added)
				}
			}
			saved, _, err := merge(merged, desired)
			if err != nil || !bytes.Equal(merged, saved) {
				t.Fatalf("rerun changed saved policy: %v\n%s", err, saved)
			}
		})
	}
	if _, _, err := merge([]byte(`[{ "src": ["*"] }]`), desired); err == nil {
		t.Fatal("expected a single rule fragment to fail whole-file validation")
	}
}
