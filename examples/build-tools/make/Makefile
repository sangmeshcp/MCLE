MCLE ?= mcle
# Free ports, so that parallel jobs do not collide.
MCLE_RUN = $(MCLE) run --port 0 --kafka-port 0 --strict=L1 --

.PHONY: test
test:
	$(MCLE_RUN) ../check.sh
