package pipeline

import (
	"fmt"
	"sort"
	"strings"

	"github.com/goccy/go-yaml/ast"
	"github.com/goccy/go-yaml/token"

	kilnv1 "github.com/itayporezky/kiln/gen/kiln/v1"
)

// entry is one key/value pair of a YAML mapping, with the key's position.
type entry struct {
	key    string
	keyLoc *kilnv1.Location
	value  ast.Node
}

// loc returns the position of a node's first token.
func loc(n ast.Node) *kilnv1.Location {
	if n == nil {
		return &kilnv1.Location{}
	}
	tk := n.GetToken()
	if tk == nil || tk.Position == nil {
		return &kilnv1.Location{}
	}
	return &kilnv1.Location{Line: uint32(tk.Position.Line), Column: uint32(tk.Position.Column)}
}

// unwrap strips tags and anchors so callers see the underlying value.
func unwrap(n ast.Node) ast.Node {
	for {
		switch v := n.(type) {
		case *ast.TagNode:
			n = v.Value
		case *ast.AnchorNode:
			n = v.Value
		default:
			return n
		}
	}
}

func isNull(n ast.Node) bool {
	if n == nil {
		return true
	}
	_, ok := unwrap(n).(*ast.NullNode)
	return ok
}

// mapping returns the entries of a mapping node. A null value is an empty mapping.
func (c *compiler) mapping(n ast.Node, what string) []entry {
	if isNull(n) {
		return nil
	}
	var values []*ast.MappingValueNode
	switch v := unwrap(n).(type) {
	case *ast.MappingNode:
		values = v.Values
	case *ast.MappingValueNode:
		values = []*ast.MappingValueNode{v}
	case *ast.AliasNode:
		c.diags.add(loc(n), "%s: YAML aliases are not supported", what)
		return nil
	default:
		c.diags.add(loc(n), "%s must be a mapping", what)
		return nil
	}
	seen := map[string]bool{}
	var out []entry
	for _, mv := range values {
		if _, ok := mv.Key.(*ast.MergeKeyNode); ok {
			c.diags.add(loc(mv.Key), "%s: YAML merge keys (<<) are not supported", what)
			continue
		}
		key := mv.Key.GetToken().Value
		if seen[key] {
			c.diags.add(loc(mv.Key), "%s: duplicate key %q", what, key)
			continue
		}
		seen[key] = true
		out = append(out, entry{key: key, keyLoc: loc(mv.Key), value: mv.Value})
	}
	return out
}

// scalar returns a scalar's text. Numbers and booleans are returned as written.
func (c *compiler) scalar(n ast.Node, what string) (string, bool) {
	switch v := unwrap(n).(type) {
	case *ast.StringNode:
		return v.Value, true
	case *ast.LiteralNode:
		return v.Value.Value, true
	case *ast.IntegerNode, *ast.FloatNode, *ast.BoolNode:
		return v.GetToken().Value, true
	case *ast.NullNode:
		c.diags.add(loc(n), "%s must not be empty", what)
	case *ast.AliasNode:
		c.diags.add(loc(n), "%s: YAML aliases are not supported", what)
	default:
		c.diags.add(loc(n), "%s must be a string", what)
	}
	return "", false
}

// stringList accepts a single scalar or a sequence of scalars.
func (c *compiler) stringList(n ast.Node, what string) []string {
	if isNull(n) {
		return nil
	}
	seq, ok := unwrap(n).(*ast.SequenceNode)
	if !ok {
		if s, ok := c.scalar(n, what); ok {
			return []string{s}
		}
		return nil
	}
	var out []string
	for _, item := range seq.Values {
		if s, ok := c.scalar(item, what+" item"); ok {
			out = append(out, s)
		}
	}
	return out
}

// exprStart returns where an expression's text starts, accounting for quotes.
// For block scalars it returns the indicator position.
func exprStart(n ast.Node) (*kilnv1.Location, bool) {
	l := loc(n)
	tk := unwrap(n).GetToken()
	if tk == nil {
		return l, false
	}
	switch tk.Type {
	case token.SingleQuoteType, token.DoubleQuoteType:
		l.Column++
		return l, true
	case token.LiteralType, token.FoldedType:
		return l, false
	}
	return l, true
}

// checkKeys reports keys that aren't allowed. Keys in future are known parts of
// the design that v0 doesn't implement yet.
func (c *compiler) checkKeys(entries []entry, allowed, future []string, where string) {
	for _, e := range entries {
		if contains(allowed, e.key) {
			continue
		}
		if contains(future, e.key) {
			c.diags.add(e.keyLoc, "%s: %q is not supported in v0 yet", where, e.key)
			continue
		}
		msg := fmt.Sprintf("%s: unknown key %q", where, e.key)
		if s := closest(e.key, allowed); s != "" {
			msg += fmt.Sprintf(" (did you mean %q?)", s)
		}
		c.diags.add(e.keyLoc, "%s", msg)
	}
}

func contains(list []string, s string) bool {
	for _, v := range list {
		if v == s {
			return true
		}
	}
	return false
}

// closest returns the candidate within edit distance 2 of s, if any.
func closest(s string, candidates []string) string {
	best, bestDist := "", 3
	sorted := append([]string(nil), candidates...)
	sort.Strings(sorted)
	for _, cand := range sorted {
		if d := editDistance(strings.ToLower(s), cand); d < bestDist {
			best, bestDist = cand, d
		}
	}
	return best
}

// editDistance is the optimal string alignment distance: insertions,
// deletions, substitutions and swaps of adjacent letters each cost 1, so
// typos like "rnu" are closest to "run".
func editDistance(a, b string) int {
	d := make([][]int, len(a)+1)
	for i := range d {
		d[i] = make([]int, len(b)+1)
		d[i][0] = i
	}
	for j := range d[0] {
		d[0][j] = j
	}
	for i := 1; i <= len(a); i++ {
		for j := 1; j <= len(b); j++ {
			cost := 1
			if a[i-1] == b[j-1] {
				cost = 0
			}
			d[i][j] = min(d[i-1][j]+1, d[i][j-1]+1, d[i-1][j-1]+cost)
			if i > 1 && j > 1 && a[i-1] == b[j-2] && a[i-2] == b[j-1] {
				d[i][j] = min(d[i][j], d[i-2][j-2]+1)
			}
		}
	}
	return d[len(a)][len(b)]
}
