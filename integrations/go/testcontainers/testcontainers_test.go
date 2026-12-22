package mcletc

import (
	"os"
	"testing"

	"github.com/sangmeshcp/MCLE/integrations/go/mcletest"
)

// Needs Docker and MCLE_IMAGE built from this repository.
func TestStart(t *testing.T) {
	image := os.Getenv("MCLE_IMAGE")
	if image == "" {
		t.Skip("set MCLE_IMAGE to run")
	}
	c := Start(t, image)
	c.AssertNoGaps(mcletest.L2, mcletest.AllowNoCalls())
}
