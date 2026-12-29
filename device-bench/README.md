Phone vs PC benchmark (results: ../PHONE-BENCHMARKS.md, raw data: ../logs/device-bench/).

  ./pc-bench.sh        llama-bench on this PC for every model in its list (skips models already measured)
  ./phone-bench.sh     same on the USB phone (adb; models must be in /data/local/tmp/llm/models, binary from
                       ../bin/llama.cpp/android-current); runs phone-run1.sh on the phone per model
  python3 report.py    rebuilds ../PHONE-BENCHMARKS.md from the raw data

Delete a model's files in ../logs/device-bench/{pc,phone}/ to measure it again.
