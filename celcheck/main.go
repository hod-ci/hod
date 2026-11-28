// Command celcheck is cel-go's type checker as a WASI reactor module, called
// from Rust through wasmtime. One instance loads the descriptors once and then
// answers check requests. Requests and responses are JSON in linear memory.
package main

import (
	"encoding/json"
	"strings"
	"unsafe"

	"cel.dev/cel-go/cel"
	"cel.dev/cel-go/checker"
	"cel.dev/cel-go/common/ast"
	"cel.dev/cel-go/common/types"
	"cel.dev/cel-go/ext"
	"google.golang.org/protobuf/proto"
	"google.golang.org/protobuf/types/descriptorpb"
)

func main() {}

var (
	in, out []byte
	base    *cel.Env
)

//go:wasmexport alloc
func alloc(n int32) uint32 {
	in = make([]byte, n)
	return uint32(uintptr(unsafe.Pointer(&in[0])))
}

// call handles the request in the buffer from alloc and returns the response
// as ptr<<32 | len.
//
//go:wasmexport call
func call() uint64 {
	var resp any
	var req request
	if err := json.Unmarshal(in, &req); err != nil {
		resp = map[string]string{"fatal": err.Error()}
	} else if req.Op == "init" {
		resp = initEnv(req.Descriptors)
	} else {
		resp = check(req)
	}
	out, _ = json.Marshal(resp)
	return uint64(uintptr(unsafe.Pointer(&out[0])))<<32 | uint64(len(out))
}

type request struct {
	Op          string `json:"op"`
	Descriptors []byte `json:"descriptors"` // base64 in JSON
	Source      string `json:"source"`
	Decls       []decl `json:"decls"`
}

type decl struct {
	Name string `json:"name"`
	Type string `json:"type"`
}

type issue struct {
	Offset int    `json:"offset"` // byte offset in source
	Msg    string `json:"msg"`
}

type response struct {
	Type    string  `json:"type,omitempty"`
	Errors  []issue `json:"errors,omitempty"`
	CostMin uint64  `json:"cost_min"`
	CostMax uint64  `json:"cost_max"`
	Fatal   string  `json:"fatal,omitempty"`
}

func initEnv(descs []byte) response {
	var fds descriptorpb.FileDescriptorSet
	if err := proto.Unmarshal(descs, &fds); err != nil {
		return response{Fatal: err.Error()}
	}
	env, err := cel.NewEnv(cel.TypeDescs(&fds), ext.Strings(), ext.Bindings(), changed())
	if err != nil {
		return response{Fatal: err.Error()}
	}
	base = env
	return response{}
}

// maxChangedPatterns is how many patterns one changed() call takes.
const maxChangedPatterns = 10

// changed declares Kiln's changed("proto/**", "buf.yaml"): whether a file in
// event.changed_files matches one of the patterns. Only the declaration is
// here; kiln-cel evaluates it. CEL has no variadic functions, so there is an
// overload for each number of patterns.
func changed() cel.EnvOption {
	overloads := make([]cel.FunctionOpt, 0, maxChangedPatterns)
	args := make([]*cel.Type, 0, maxChangedPatterns)
	for n := 1; n <= maxChangedPatterns; n++ {
		args = append(args, cel.StringType)
		id := "changed_" + strings.Repeat("string_", n-1) + "string"
		overloads = append(overloads, cel.Overload(id, append([]*cel.Type(nil), args...), cel.BoolType))
	}
	return cel.Function("changed", overloads...)
}

// parseType reads "bool", "kiln.v1.Event", "list(T)", "map(K,V)".
func parseType(s string) (*cel.Type, error) {
	s = strings.TrimSpace(s)
	switch s {
	case "bool":
		return cel.BoolType, nil
	case "int":
		return cel.IntType, nil
	case "uint":
		return cel.UintType, nil
	case "double":
		return cel.DoubleType, nil
	case "string":
		return cel.StringType, nil
	case "bytes":
		return cel.BytesType, nil
	case "dyn", "":
		return cel.DynType, nil
	}
	if inner, ok := strings.CutPrefix(s, "list("); ok {
		el, err := parseType(strings.TrimSuffix(inner, ")"))
		return cel.ListType(el), err
	}
	if inner, ok := strings.CutPrefix(s, "map("); ok {
		k, v, _ := strings.Cut(strings.TrimSuffix(inner, ")"), ",")
		kt, err := parseType(k)
		if err != nil {
			return nil, err
		}
		vt, err := parseType(v)
		return cel.MapType(kt, vt), err
	}
	return cel.ObjectType(s), nil
}

func check(req request) response {
	if base == nil {
		return response{Fatal: "not initialized"}
	}
	opts := make([]cel.EnvOption, 0, len(req.Decls))
	for _, d := range req.Decls {
		t, err := parseType(d.Type)
		if err != nil {
			return response{Fatal: err.Error()}
		}
		opts = append(opts, cel.Variable(d.Name, t))
	}
	env, err := base.Extend(opts...)
	if err != nil {
		return response{Fatal: err.Error()}
	}
	parsed, iss := env.Parse(req.Source)
	if iss.Err() == nil {
		rewriteJobIndexes(parsed.NativeRep().Expr(), ast.NewExprFactory(), nil)
		parsed, iss = env.Check(parsed)
	}
	if iss.Err() != nil {
		var resp response
		lines := strings.SplitAfter(req.Source, "\n")
		for _, e := range iss.Errors() {
			resp.Errors = append(resp.Errors, issue{Offset: offset(lines, e.Location.Line(), e.Location.Column()), Msg: e.Message})
		}
		return resp
	}
	resp := response{Type: cel.FormatCELType(parsed.OutputType())}
	if est, err := env.EstimateCost(parsed, kilnSizes{}); err == nil {
		resp.CostMin, resp.CostMax = est.Min, est.Max
	}
	return resp
}

// rewriteJobIndexes turns `jobs["build-linux"]` (or `steps["scan"]`), and
// any `["<literal>"]` further along a path that starts at `jobs` or
// `steps`, into a field selection.
// Kiln declares what a job reads of the jobs it needs as dotted variables
// (`jobs.build-linux.outputs.version`), which cel-go resolves by name; an
// index wouldn't resolve, and a job name with "-" can't be written as a
// selection. The rewritten tree is only type-checked: cel-rust evaluates
// the source, where `jobs` is a map. `shadow` holds comprehension
// variables, which hide the global `jobs`.
func rewriteJobIndexes(e ast.Expr, fac ast.ExprFactory, shadow []string) {
	switch e.Kind() {
	case ast.CallKind:
		c := e.AsCall()
		if c.IsMemberFunction() {
			rewriteJobIndexes(c.Target(), fac, shadow)
		}
		for _, a := range c.Args() {
			rewriteJobIndexes(a, fac, shadow)
		}
		if c.FunctionName() == "_[_]" && len(c.Args()) == 2 && rootedAtJobs(c.Args()[0], shadow) {
			if lit := c.Args()[1]; lit.Kind() == ast.LiteralKind {
				if s, ok := lit.AsLiteral().(types.String); ok {
					e.SetKindCase(fac.NewSelect(e.ID(), c.Args()[0], string(s)))
				}
			}
		}
	case ast.SelectKind:
		rewriteJobIndexes(e.AsSelect().Operand(), fac, shadow)
	case ast.ListKind:
		for _, x := range e.AsList().Elements() {
			rewriteJobIndexes(x, fac, shadow)
		}
	case ast.MapKind:
		for _, en := range e.AsMap().Entries() {
			m := en.AsMapEntry()
			rewriteJobIndexes(m.Key(), fac, shadow)
			rewriteJobIndexes(m.Value(), fac, shadow)
		}
	case ast.StructKind:
		for _, f := range e.AsStruct().Fields() {
			rewriteJobIndexes(f.AsStructField().Value(), fac, shadow)
		}
	case ast.ComprehensionKind:
		c := e.AsComprehension()
		rewriteJobIndexes(c.IterRange(), fac, shadow)
		rewriteJobIndexes(c.AccuInit(), fac, shadow)
		inner := append(append([]string(nil), shadow...), c.IterVar(), c.AccuVar())
		if c.HasIterVar2() {
			inner = append(inner, c.IterVar2())
		}
		rewriteJobIndexes(c.LoopCondition(), fac, inner)
		rewriteJobIndexes(c.LoopStep(), fac, inner)
		rewriteJobIndexes(c.Result(), fac, inner)
	}
}

// rootedAtJobs reports whether e is the global `jobs` or `steps` (a job's
// earlier steps, declared the same way), or a selection from it.
func rootedAtJobs(e ast.Expr, shadow []string) bool {
	switch e.Kind() {
	case ast.IdentKind:
		root := e.AsIdent()
		if root != "jobs" && root != "steps" {
			return false
		}
		for _, s := range shadow {
			if s == root {
				return false
			}
		}
		return true
	case ast.SelectKind:
		return !e.AsSelect().IsTestOnly() && rootedAtJobs(e.AsSelect().Operand(), shadow)
	}
	return false
}

// offset turns a 1-based line and 0-based column in code points into a byte offset.
func offset(lines []string, line, col int) int {
	off := 0
	for i := 0; i < line-1 && i < len(lines); i++ {
		off += len(lines[i])
	}
	if line-1 < len(lines) {
		for i := range lines[line-1] {
			if col == 0 {
				return off + i
			}
			col--
		}
		return off + len(lines[line-1])
	}
	return off
}

// Upper bounds on the size of values in Kiln's contexts, so cost estimates
// are finite. Events with larger values are rejected before evaluation.
const (
	maxListSize   = 10_000 // e.g. event.changed_files
	maxStringSize = 64 << 10
)

// A step output (jobs.<job>.outputs.<name>) is at most 16 KiB however it is
// split. The estimator bounds a list's length and its items' size
// separately and multiplies them, so a list output is taken as up to
// outputListItems items of up to outputListItems bytes: the right total
// for join() and loops. Runtime limits (a deadline and an iteration cap)
// still bound a list of many short items.
const (
	maxOutputSize   = 16 << 10
	outputListItems = 128
)

// outputSize bounds a step output, or an item of a list output.
func outputSize(n checker.AstNode, path []string) *checker.SizeEstimate {
	switch {
	case n.Type().Kind() == types.ListKind:
		return &checker.SizeEstimate{Min: 0, Max: outputListItems}
	case len(path) > 1 && path[len(path)-1] == "@items":
		return &checker.SizeEstimate{Min: 0, Max: outputListItems}
	case n.Type().Kind() == types.StringKind:
		return &checker.SizeEstimate{Min: 0, Max: maxOutputSize}
	}
	return nil
}

// kilnSizes bounds every list, map and string an expression reads. A
// template's input (inputs.<name>) is held to an output's size when it is
// evaluated, so it is bounded as one.
type kilnSizes struct{}

func (kilnSizes) EstimateSize(n checker.AstNode) *checker.SizeEstimate {
	if p := n.Path(); len(p) > 0 && ((strings.HasPrefix(p[0], "jobs.") || strings.HasPrefix(p[0], "steps.")) && strings.Contains(p[0], ".outputs.") || strings.HasPrefix(p[0], "inputs.")) {
		return outputSize(n, p)
	}
	switch n.Type().Kind() {
	case types.ListKind, types.MapKind:
		return &checker.SizeEstimate{Min: 0, Max: maxListSize}
	case types.StringKind, types.BytesKind:
		return &checker.SizeEstimate{Min: 0, Max: maxStringSize}
	}
	return nil
}

func (kilnSizes) EstimateCallCost(string, string, *checker.AstNode, []checker.AstNode) *checker.CallEstimate {
	return nil
}
