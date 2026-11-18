package pipeline

import (
	"fmt"
	"strings"

	"cel.dev/cel-go/cel"
	"cel.dev/cel-go/common/types"
	"cel.dev/cel-go/common/types/ref"
	"cel.dev/cel-go/ext"

	kilnv1 "github.com/itayporezky/kiln/gen/kiln/v1"
)

// costLimit bounds the work one expression may do, so untrusted pipelines
// can be evaluated safely on the server (ADR-0002).
const costLimit = 1_000_000

// Checker holds the type-checked programs for every expression in a pipeline.
type Checker struct {
	pipeline *kilnv1.Pipeline
	programs map[*kilnv1.Expr]cel.Program
}

// Tri is the result of evaluating a condition that may depend on values not
// known yet, such as the results of other jobs.
type Tri int

// Possible condition results.
const (
	False Tri = iota
	True
	Unknown
)

// Context holds the values expressions are evaluated against.
type Context struct {
	Event *kilnv1.Event
	// Vars are the evaluated vars, from EvalVars.
	Vars map[string]ref.Val
	// Jobs are the results of finished jobs. Nil means not known yet, which
	// makes conditions that read jobs.* evaluate to Unknown.
	Jobs map[string]*kilnv1.JobResult
}

func baseEnv() (*cel.Env, error) {
	return cel.NewEnv(
		cel.Types(&kilnv1.Event{}, &kilnv1.JobResult{}),
		cel.Variable("event", cel.ObjectType("kiln.v1.Event")),
		cel.Variable("jobs", cel.MapType(cel.StringType, cel.ObjectType("kiln.v1.JobResult"))),
		ext.Strings(),
		ext.Bindings(),
	)
}

// newChecker type-checks every expression and records problems in c.diags.
// Vars are checked in dependency order; each becomes a typed variable
// `vars.<name>` for the expressions after it.
func newChecker(p *kilnv1.Pipeline, c *compiler) *Checker {
	chk := &Checker{pipeline: p, programs: map[*kilnv1.Expr]cel.Program{}}
	env, err := baseEnv()
	if err != nil {
		c.diags.add(nil, "internal error: CEL environment: %v", err)
		return chk
	}
	for _, v := range p.Vars {
		t := chk.check(env, v.Expr, c, nil)
		if t == nil {
			t = cel.DynType // keep going without cascading "undeclared" errors
		}
		env, err = env.Extend(cel.Variable("vars."+v.Name, t))
		if err != nil {
			c.diags.add(v.Expr.Location, "internal error: declaring vars.%s: %v", v.Name, err)
			return chk
		}
	}
	for _, j := range p.Jobs {
		chk.check(env, j.Condition, c, cel.BoolType)
		chk.checkTemplate(env, j.Image, c)
		for _, t := range j.Env {
			chk.checkTemplate(env, t, c)
		}
		for _, s := range j.Steps {
			chk.check(env, s.Condition, c, cel.BoolType)
			for _, t := range s.Env {
				chk.checkTemplate(env, t, c)
			}
		}
	}
	return chk
}

// templateTypes are the result types a ${{ }} part may have; they are
// converted to strings when evaluated.
var templateTypes = map[string]bool{"string": true, "int": true, "uint": true, "double": true, "bool": true, "dyn": true}

func (chk *Checker) checkTemplate(env *cel.Env, t *kilnv1.Template, c *compiler) {
	if t == nil {
		return
	}
	for _, part := range t.Parts {
		if x := part.GetExpr(); x != nil {
			if typ := chk.check(env, x, c, nil); typ != nil && !templateTypes[typ.String()] {
				c.diags.add(x.Location, "%s: ${{ %s }} is %s; only strings, numbers and booleans can be put into text", c.exprs[x].where, x.Source, typ)
			}
		}
	}
}

// check compiles one expression. If want is set, the result must have that
// type (or dyn, checked at runtime). It returns the result type, or nil on error.
func (chk *Checker) check(env *cel.Env, x *kilnv1.Expr, c *compiler, want *cel.Type) *cel.Type {
	if x == nil {
		return nil
	}
	info := c.exprs[x]
	if chk.unknownVars(x, c) {
		return nil
	}
	ast, iss := env.Compile(x.Source)
	if iss.Err() != nil {
		for _, e := range iss.Errors() {
			l := x.Location
			if info.node != nil {
				if start, exact := exprStart(info.node); exact && e.Location.Line() == 1 {
					l = &kilnv1.Location{Line: start.Line, Column: start.Column + uint32(e.Location.Column())}
				}
			}
			c.diags.add(l, "%s: %s (in %q)", info.where, e.Message, x.Source)
		}
		return nil
	}
	t := ast.OutputType()
	if want != nil && !t.IsExactType(want) && !t.IsDyn() {
		c.diags.add(x.Location, "%s: must be %s, but %q is %s", info.where, want, x.Source, t)
		return nil
	}
	prg, err := env.Program(ast, cel.EvalOptions(cel.OptPartialEval), cel.CostLimit(costLimit))
	if err != nil {
		c.diags.add(x.Location, "%s: %v", info.where, err)
		return nil
	}
	x.ResultType = t.String()
	chk.programs[x] = prg
	return t
}

// unknownVars reports vars.<name> references to vars that don't exist, which
// CEL would otherwise report as the less helpful "undeclared reference to 'vars'".
func (chk *Checker) unknownVars(x *kilnv1.Expr, c *compiler) bool {
	var names []string
	for _, v := range chk.pipeline.Vars {
		names = append(names, v.Name)
	}
	found := false
	for _, m := range varRefRE.FindAllStringSubmatch(x.Source, -1) {
		if contains(names, m[1]) {
			continue
		}
		found = true
		msg := fmt.Sprintf("%s: unknown var %q", c.exprs[x].where, "vars."+m[1])
		if s := closest(m[1], names); s != "" {
			msg += fmt.Sprintf(" (did you mean %q?)", "vars."+s)
		}
		c.diags.add(x.Location, "%s", msg)
	}
	return found
}

// EvalVars evaluates the pipeline's vars in order.
func (chk *Checker) EvalVars(ev *kilnv1.Event) (map[string]ref.Val, error) {
	ctx := &Context{Event: ev, Vars: map[string]ref.Val{}, Jobs: map[string]*kilnv1.JobResult{}}
	for _, v := range chk.pipeline.Vars {
		out, err := chk.eval(v.Expr, ctx)
		if err != nil {
			return nil, fmt.Errorf("vars.%s: %w", v.Name, err)
		}
		ctx.Vars[v.Name] = out
	}
	return ctx.Vars, nil
}

// Condition evaluates an `if:`. A nil expression means "always".
func (chk *Checker) Condition(x *kilnv1.Expr, ctx *Context) (Tri, error) {
	if x == nil {
		return True, nil
	}
	out, err := chk.eval(x, ctx)
	if err != nil {
		return False, err
	}
	if types.IsUnknown(out) {
		return Unknown, nil
	}
	b, ok := out.Value().(bool)
	if !ok {
		return False, fmt.Errorf("%q evaluated to %s, not bool", x.Source, out.Type().TypeName())
	}
	if b {
		return True, nil
	}
	return False, nil
}

// Template renders a template. known is false if a part depends on values not
// known yet; the unknown parts are left as ${{ expr }}.
func (chk *Checker) Template(t *kilnv1.Template, ctx *Context) (s string, known bool, err error) {
	if t == nil {
		return "", true, nil
	}
	var b strings.Builder
	known = true
	for _, part := range t.Parts {
		if lit, ok := part.Part.(*kilnv1.TemplatePart_Literal); ok {
			b.WriteString(lit.Literal)
			continue
		}
		x := part.GetExpr()
		out, err := chk.eval(x, ctx)
		if err != nil {
			return "", false, err
		}
		if types.IsUnknown(out) {
			known = false
			b.WriteString("${{ " + x.Source + " }}")
			continue
		}
		str := out.ConvertToType(types.StringType)
		if types.IsError(str) {
			return "", false, fmt.Errorf("%q: %v", x.Source, str)
		}
		b.WriteString(str.Value().(string))
	}
	return b.String(), known, nil
}

func (chk *Checker) eval(x *kilnv1.Expr, ctx *Context) (ref.Val, error) {
	prg := chk.programs[x]
	if prg == nil {
		return nil, fmt.Errorf("expression %q was not compiled", x.Source)
	}
	vars := map[string]any{"event": ctx.Event}
	for name, v := range ctx.Vars {
		vars["vars."+name] = v
	}
	var act any = vars
	if ctx.Jobs != nil {
		vars["jobs"] = ctx.Jobs
	} else {
		pa, err := cel.PartialVars(vars, cel.AttributePattern("jobs"))
		if err != nil {
			return nil, err
		}
		act = pa
	}
	out, _, err := prg.Eval(act)
	if err != nil {
		return nil, err
	}
	return out, nil
}
