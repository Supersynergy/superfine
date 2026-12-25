#!/bin/sh
# Runs after the agent, in the same folder. Exit status 0 means solved.
[ "$(cat output.txt)" = "$(($1 * 2))" ]
