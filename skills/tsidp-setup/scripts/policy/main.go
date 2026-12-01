// Merge scoped tsidp grants into a whole HuJSON policy on stdout.
package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	"io"
	"net/netip"
	"net/url"
	"os"
	"regexp"
	"slices"
	"strconv"
	"strings"
)

const capability = "tailscale.com/cap/tsidp"

type grant struct {
	Src []string               `json:"src"`
	Dst []string               `json:"dst"`
	IP  []string               `json:"ip,omitempty"`
	App map[string][]tsidpRule `json:"app,omitempty"`
}

type tsidpRule struct {
	Admin     bool     `json:"allow_admin_ui,omitempty"`
	Users     []string `json:"users,omitempty"`
	Resources []string `json:"resources,omitempty"`
}

type host struct {
	Backend  string   `json:"backend"`
	Resource string   `json:"resource"`
	Users    []string `json:"users"`
}

type selection struct {
	IssuerHTTPSPort uint16 `json:"issuer_https_port"`
	Issuer          string `json:"issuer"`
	Operator        string `json:"operator"`
	PWA             string `json:"pwa_origin"`
	Relay           string `json:"relay"`
	Hosts           []host `json:"hosts"`
}

var (
	originHost = regexp.MustCompile(`^[a-z0-9.-]+(?::[1-9][0-9]*)?$`)
	loginName  = regexp.MustCompile(`^[^\s:@*]+@[^\s:@*]+$`)
	tagName    = regexp.MustCompile(`^tag:[A-Za-z][A-Za-z0-9-]*$`)
	hostPath   = regexp.MustCompile(`^/h/[a-z0-9][a-z0-9_-]*/api$`)
)

func node(selector string) bool {
	addr, err := netip.ParseAddr(selector)
	return tagName.MatchString(selector) || (err == nil && addr.Zone() == "")
}

func unique(values []string) []string {
	slices.Sort(values)
	return slices.Compact(values)
}

func (s selection) grants() ([]grant, error) {
	pwa, err := url.Parse(s.PWA)
	if err != nil || pwa.Scheme != "https" || s.PWA != "https://"+pwa.Host ||
		!originHost.MatchString(pwa.Host) || pwa.Port() == "443" {
		return nil, fmt.Errorf("pwa_origin must be a canonical HTTPS origin without a trailing slash")
	}
	port := pwa.Port()
	if port == "" {
		port = "443"
	}
	if n, err := strconv.ParseUint(port, 10, 16); err != nil || n == 0 {
		return nil, fmt.Errorf("invalid PWA origin port")
	}
	if !node(s.Issuer) || (s.Relay != "" && !node(s.Relay)) || !loginName.MatchString(s.Operator) {
		return nil, fmt.Errorf("issuer and optional relay need specific IP/tag selectors and operator needs a login")
	}
	if len(s.Hosts) == 0 {
		return nil, fmt.Errorf("select at least one Niles host")
	}
	network := []string{s.Operator}
	var pwaUsers []string
	resources := make(map[string]bool)
	grants := []grant{{
		Src: []string{s.Operator}, Dst: []string{s.Issuer},
		App: map[string][]tsidpRule{capability: {{Admin: true}}},
	}}
	slices.SortFunc(s.Hosts, func(a, b host) int {
		return strings.Compare(a.Resource, b.Resource)
	})
	for _, host := range s.Hosts {
		path, sameOrigin := strings.CutPrefix(host.Resource, s.PWA)
		if !node(host.Backend) || !sameOrigin ||
			!(hostPath.MatchString(path) || (len(s.Hosts) == 1 && path == "/api")) ||
			len(host.Users) == 0 ||
			resources[host.Resource] {
			return nil, fmt.Errorf("each host needs a backend IP/tag, distinct PWA API resource and users")
		}
		resources[host.Resource] = true
		for _, user := range host.Users {
			if !loginName.MatchString(user) {
				return nil, fmt.Errorf("expected a specific login for %s", host.Resource)
			}
		}
		users := unique(host.Users)
		pwaUsers = append(pwaUsers, users...)
		network = append(network, host.Backend)
		network = append(network, users...)
		grants = append(grants, grant{
			Src: users, Dst: []string{s.Issuer},
			App: map[string][]tsidpRule{capability: {{Users: users, Resources: []string{host.Resource}}}},
		})
	}
	issuerPort := s.IssuerHTTPSPort
	if issuerPort == 0 {
		issuerPort = 443
	}
	grants = append(grants, grant{Src: unique(network), Dst: []string{s.Issuer}, IP: []string{fmt.Sprintf("tcp:%d", issuerPort)}})
	if s.Relay != "" {
		grants = append(grants, grant{Src: unique(pwaUsers), Dst: []string{s.Relay}, IP: []string{"tcp:" + port}})
	}
	return grants, nil
}

func readSelection(path string) (selection, error) {
	var s selection
	f, err := os.Open(path)
	if err != nil {
		return s, err
	}
	defer f.Close()
	decoder := json.NewDecoder(f)
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(&s); err != nil {
		return s, err
	}
	if err := decoder.Decode(new(any)); err != io.EOF {
		return s, fmt.Errorf("selection must contain one JSON document")
	}
	return s, nil
}

func run(args []string, output, diagnostics io.Writer) error {
	if len(args) != 2 {
		return fmt.Errorf("usage: go run . <current-policy.hujson> <selection.json>")
	}
	s, err := readSelection(args[1])
	if err != nil {
		return err
	}
	grants, err := s.grants()
	if err != nil {
		return err
	}
	current, err := os.ReadFile(args[0])
	if err != nil {
		return err
	}
	merged, broad, err := merge(current, grants)
	if err != nil {
		return err
	}
	for _, rule := range broad {
		fmt.Fprintf(diagnostics, "Existing wildcard access in %s. Review its scope separately.\n", rule)
	}
	if bytes.Equal(current, merged) {
		fmt.Fprintln(diagnostics, "Scoped grants already present.")
	}
	fmt.Fprintln(diagnostics, "HuJSON validated locally. Use Tailscale to validate the policy and effective access.")
	_, err = output.Write(merged)
	return err
}

func main() {
	if err := run(os.Args[1:], os.Stdout, os.Stderr); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}
