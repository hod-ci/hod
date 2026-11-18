package pipeline

import (
	"fmt"
	"sort"
	"strings"

	kilnv1 "github.com/itayporezky/kiln/gen/kiln/v1"
)

// Diagnostic is one problem found while compiling a pipeline.
type Diagnostic struct {
	Line    uint32
	Column  uint32
	Message string
}

// Diagnostics is a list of problems. It implements error.
type Diagnostics struct {
	Path  string
	Items []Diagnostic
}

func (d *Diagnostics) add(l *kilnv1.Location, format string, args ...any) {
	var line, col uint32
	if l != nil {
		line, col = l.GetLine(), l.GetColumn()
	}
	d.Items = append(d.Items, Diagnostic{Line: line, Column: col, Message: fmt.Sprintf(format, args...)})
}

// Empty reports whether there are no problems.
func (d *Diagnostics) Empty() bool { return d == nil || len(d.Items) == 0 }

// Error formats every problem as "path:line:col: message", sorted by position.
func (d *Diagnostics) Error() string {
	items := append([]Diagnostic(nil), d.Items...)
	sort.SliceStable(items, func(i, j int) bool {
		if items[i].Line != items[j].Line {
			return items[i].Line < items[j].Line
		}
		return items[i].Column < items[j].Column
	})
	var b strings.Builder
	for i, it := range items {
		if i > 0 {
			b.WriteByte('\n')
		}
		fmt.Fprintf(&b, "%s:%d:%d: %s", d.Path, it.Line, it.Column, it.Message)
	}
	return b.String()
}
