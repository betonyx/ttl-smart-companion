#!/usr/bin/env bash
set -e
echo "Installing Python dependencies for TTL Smart Companion..."
python3 -m pip install --upgrade pip
python3 -m pip install -r requirements.txt
echo "Done! You can now launch TTL Smart Companion."
