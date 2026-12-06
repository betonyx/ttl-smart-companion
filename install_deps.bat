@echo off
echo Installing Python dependencies for TTL Smart Companion...
python -m pip install --upgrade pip
python -m pip install -r requirements.txt
echo Done! You can now launch TTL Smart Companion.
pause
