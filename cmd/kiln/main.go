// Command kiln is the Kiln CLI.
package main

import (
	"fmt"
	"os"

	kilnv1 "github.com/itayporezky/kiln/gen/kiln/v1"
)

func main() {
	if len(os.Args) > 1 && os.Args[1] == "version" {
		fmt.Println("kiln dev")
		return
	}
	// Placeholder until `kiln plan` exists; proves generated code builds and links.
	_ = &kilnv1.Pipeline{Version: 0}
	fmt.Fprintln(os.Stderr, "usage: kiln version")
	os.Exit(2)
}
