# AGENTS.md

## Project Overview
This project is a GUI desktop application designed to streamline dimensional metrology (length/size measurements) on Transmission Electron Microscopy (TEM) and Scanning Electron Microscopy (SEM) images and measurement results.

## Compatibility Rules
- Unless explicitly instructed otherwise, maintain backward compatibility so that .nmjson files from previous versions can be opened without issues. However, do not branch behavior based on the file version; instead, preserve backward compatibility by ensuring that default values for newly added configuration fields replicate the previous behavior.

## Testing & Verification Rules
- If a change requires launching the GUI to verify behavior, appearance, or interaction, **do not** launch or run the GUI yourself.
- Instead, clearly summarize what changed, list the exact steps and expected behavior to check, and ask the human user to perform the GUI verification.