# Test fixture for alint, not ansible-core: a minimal stand-in module
# whose DOCUMENTATION declares only the options alint's tests rely on.

DOCUMENTATION = r'''
module: wait_for
options:
  host:
    type: str
  port:
    type: int
  timeout:
    type: int
'''


def main():
    pass
