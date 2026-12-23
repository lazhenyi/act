#!/bin/sh
echo "docker-action greeting=$INPUT_GREETING"
echo "value=from-docker" >> "$GITHUB_OUTPUT"
