# Test fixture for alint, not ansible-core: a minimal stand-in module
# whose DOCUMENTATION declares only the options alint's tests rely on.

DOCUMENTATION = r'''
module: iptables
options:
  chain:
    type: str
  log_level:
    type: str
    choices: ['0', '1', '2', '3', '4', '5', '6', '7', emerg, alert, crit, error, warning, notice, info, debug]
'''


def main():
    pass
