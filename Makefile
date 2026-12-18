.PHONY: demo test install kit-check scan trustmrr scan-only lab-demo lab-check
demo:
	python3 market.py --demo --scale quick
test:
	python3 -m unittest discover -s tests -v
install:
	python3 install_harnesskit.py
kit-check:
	python3 install_harnesskit.py --check
scan:
	python3 market.py --scale standard
trustmrr:
	python3 market.py --scale standard --sources trustmrr
scan-only:
	python3 run.py --scale standard --scan-only
lab-demo:
	python3 idea_lab.py demo
lab-check: kit-check
