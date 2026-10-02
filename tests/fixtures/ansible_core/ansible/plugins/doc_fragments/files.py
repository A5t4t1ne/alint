# Test fixture for alint, not ansible-core: a minimal doc fragment.


class ModuleDocFragment:
    DOCUMENTATION = r'''
options:
  mode:
    type: raw
  owner:
    type: str
  group:
    type: str
'''
